use askama::Template;
use aws_sdk_codebuild::types::{
    builders::EnvironmentVariableBuilder, CloudWatchLogsConfig, LogsConfig,
};
#[cfg(not(feature = "local"))]
use aws_sdk_codebuild::types::{
    ProjectArtifacts, ProjectCache, ProjectEnvironment, ProjectSource, Tag as CbTag,
};
use aws_sdk_ecr::types::{ImageIdentifier, Repository, Tag as EcrTag};
use aws_sdk_s3::primitives::ByteStream;
use shuttle_common::models::{deployment::BuildArgs, error::ApiError};
use tracing::{error, instrument};

use crate::{
    api::error::{ImageNotFound, Internal},
    config::{aws_config_defaults, BuilderConfig},
    constants::tags,
    state::models::{BuildArchitecture, Project},
    templates::BuildSpecTemplateRust,
};

pub type Result<T> = std::result::Result<T, Error>;

const CODEBUILD_X86_64_IMAGE: &str = "aws/codebuild/amazonlinux-x86_64-standard:5.0";
const CODEBUILD_ARM_64_IMAGE: &str = "aws/codebuild/amazonlinux2-aarch64-standard:3.0";

#[derive(thiserror::Error, Debug)]
pub enum Error {
    #[error(transparent)]
    S3(aws_sdk_s3::Error),
    #[error(transparent)]
    CodeBuild(aws_sdk_codebuild::Error),
    #[error(transparent)]
    Ecr(aws_sdk_ecr::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Api(#[from] ApiError),
    #[error(transparent)]
    Internal(#[from] Internal<'static>),
}

impl Error {
    fn from_s3(err: impl Into<aws_sdk_s3::Error>) -> Error {
        Error::S3(err.into())
    }
    fn from_codebuild(err: impl Into<aws_sdk_codebuild::Error>) -> Error {
        Error::CodeBuild(err.into())
    }
    fn from_ecr(err: impl Into<aws_sdk_ecr::Error>) -> Error {
        Error::Ecr(err.into())
    }
}

impl From<Error> for ApiError {
    fn from(error: Error) -> Self {
        match error {
            Error::S3(error) => ApiError::internal_safe("Failed to put build archive on S3", error),
            Error::CodeBuild(error) => {
                ApiError::internal_safe("Failed to interact with CodeBuild project", error)
            }
            Error::Ecr(error) => {
                ApiError::internal_safe("Failed to interact with ECR repository", error)
            }
            Error::Json(error) => ApiError::internal_safe("Failed to parse JSON", error),
            Error::Api(error) => error,
            Error::Internal(error) => error.into(),
        }
    }
}

#[derive(Clone)]
pub struct BuilderApi {
    pub(crate) config: BuilderConfig,
    s3: aws_sdk_s3::Client,
    codebuild: aws_sdk_codebuild::Client,
    ecr: aws_sdk_ecr::Client,
}

impl BuilderApi {
    pub async fn new(config: BuilderConfig) -> Self {
        let sdk_config = aws_config_defaults().await;
        let s3_client = if cfg!(feature = "local") {
            let s3_config_builder = aws_sdk_s3::config::Builder::from(&sdk_config);
            let s3_config = s3_config_builder.force_path_style(true).build();
            aws_sdk_s3::Client::from_conf(s3_config)
        } else {
            aws_sdk_s3::Client::new(&sdk_config)
        };
        Self {
            config,
            s3: s3_client,
            codebuild: aws_sdk_codebuild::Client::new(&sdk_config),
            ecr: aws_sdk_ecr::Client::new(&sdk_config),
        }
    }

    /// Returns the repo if it was created
    #[instrument(skip_all, fields(
        shuttle.project.id = project.id.as_ref(),
    ))]
    pub async fn create_ecr_repo_if_not_exists(
        &self,
        project: &Project,
    ) -> Result<Option<Repository>> {
        // uses lowercase to follow repo naming rules
        let name = project.id.as_ref().to_ascii_lowercase();
        let repo = match self
            .ecr
            .create_repository()
            .repository_name(&name)
            .set_tags(Some(
                [
                    (tags::USER_PROJECT, project.id.as_ref()),
                    (tags::OWNER, project.user_id.as_ref()),
                ]
                .into_iter()
                .map(|(k, v)| EcrTag::builder().key(k).value(v).build().unwrap())
                .collect::<Vec<_>>(),
            ))
            .send()
            .await
        {
            Ok(res) => Some(res.repository.expect("repo in response")),
            Err(e)
                if e.as_service_error()
                    .is_some_and(|e| e.is_repository_already_exists_exception()) =>
            {
                None
            }
            Err(e) => {
                error!(
                    error = &e as &dyn std::error::Error,
                    "failed to create ecr repo"
                );
                return Err(Error::from_ecr(e));
            }
        };
        self.ecr
            .put_lifecycle_policy()
            .repository_name(&name)
            .lifecycle_policy_text(
                serde_json::to_string(&serde_json::json!({
                  "rules": [
                    // We should always keep the "latest" tag around.
                    // This rule prevents it from being cleaned up by rule 2.
                    // Only one "latest" tag exists, so 'imageCountMoreThan 1' never matches.
                    {
                      "rulePriority": 1,
                      "description": "never expire latest",
                      "selection": {
                        "tagStatus": "tagged",
                        "tagPrefixList": [
                          "latest"
                        ],
                        "countType": "imageCountMoreThan",
                        "countNumber": 1
                      },
                      "action": {
                        "type": "expire"
                      }
                    },
                    // keep older deployments around for up to 3 days (see also rule 5)
                    {
                      "rulePriority": 2,
                      "description": "expire non-latest deployments after 3 days",
                      "selection": {
                        "tagStatus": "tagged",
                        "tagPrefixList": [
                          "depl_"
                        ],
                        "countType": "sinceImagePushed",
                        "countUnit": "days",
                        "countNumber": 3
                      },
                      "action": {
                        "type": "expire"
                      }
                    },
                    // Rule 4 deletes previous caches.
                    // This deletes the latest cache if it sits around unused for a week.
                    {
                      "rulePriority": 3,
                      "description": "expire build cache after 7 days",
                      "selection": {
                        "tagStatus": "tagged",
                        "tagPrefixList": [
                          "buildcache"
                        ],
                        "countType": "sinceImagePushed",
                        "countUnit": "days",
                        "countNumber": 7
                      },
                      "action": {
                        "type": "expire"
                      }
                    },
                    {
                      "rulePriority": 4,
                      "description": "delete untagged images",
                      "selection": {
                        "tagStatus": "untagged",
                        "countType": "imageCountMoreThan",
                        "countNumber": 1
                      },
                      "action": {
                        "type": "expire"
                      }
                    },
                    // mainly targets old deployment images,
                    // the purpose is to store up to ~3 of the latest deployments
                    {
                      "rulePriority": 5,
                      "description": "delete excessive images",
                      "selection": {
                        "tagStatus": "any",
                        "countType": "imageCountMoreThan",
                        "countNumber": 5
                      },
                      "action": {
                        "type": "expire"
                      }
                    }
                  ]
                }))
                .unwrap(),
            )
            .send()
            .await
            .map_err(|e| {
                error!(
                    error = &e as &dyn std::error::Error,
                    "failed to set lifecycle policy"
                );
                Error::from_ecr(e)
            })?;

        Ok(repo)
    }

    #[instrument(skip(self))]
    pub async fn delete_ecr_repo_if_exists(&self, repo_name: &str) -> Result<()> {
        match self
            .ecr
            .delete_repository()
            .repository_name(repo_name)
            .force(true)
            .send()
            .await
        {
            Ok(_) => {}
            // ignore repository not empty failure locally (localstack ECR does not seem to respect the force flag)
            #[cfg(feature = "local")]
            Err(e)
                if e.as_service_error()
                    .is_some_and(|e| e.is_repository_not_empty_exception()) =>
            {
                tracing::warn!("Ignoring repository not empty error locally: {e}");
            }
            Err(e)
                if e.as_service_error()
                    .is_some_and(|e| e.is_repository_not_found_exception()) => {}
            Err(e) => {
                error!(
                    error = &e as &dyn std::error::Error,
                    "failed to delete repo"
                );
                return Err(Error::from_ecr(e));
            }
        }

        Ok(())
    }

    /// If the image exists, returns archs in the image index manifest list filtered down to the archs we support to deploy.
    /// Errors if image is not found.
    #[instrument(skip_all, fields(
        shuttle.project.id = project_id,
    ))]
    pub async fn find_ecr_image_archs(
        &self,
        project_id: &str,
        image_uri: &str,
    ) -> Result<Vec<BuildArchitecture>> {
        let name = project_id.to_ascii_lowercase();
        // assume image uri has tag, fall back to latest if not. if image uri or tag is invalid in some way it should lead to Image not found
        let tag = image_uri.split(':').next_back().unwrap_or("latest");
        let image_indent = ImageIdentifier::builder().image_tag(tag).build();

        match self
            .ecr
            .describe_images()
            .repository_name(&name)
            .image_ids(image_indent.clone())
            .send()
            .await
        {
            Ok(_) => {
                match self
                    .ecr
                    .batch_get_image()
                    .repository_name(&name)
                    .image_ids(image_indent)
                    // this doesn't seem to affect the output
                    .accepted_media_types("application/vnd.docker.distribution.manifest.v2+json")
                    .send()
                    .await
                {
                    Ok(images) => {
                        let manifest = images
                            .images()
                            .first()
                            .and_then(|i| i.image_manifest())
                            .ok_or(Internal("expected image manifest in response"))?;
                        let manifest: oci_spec::image::ImageIndex = serde_json::from_str(manifest)?;
                        let archs = manifest
                            .manifests()
                            .iter()
                            .filter_map(|m| m.platform().clone())
                            .filter_map(|p| match p.architecture() {
                                oci_spec::image::Arch::ARM64 => Some(BuildArchitecture::arm64),
                                oci_spec::image::Arch::Amd64 => Some(BuildArchitecture::x86_64),
                                _ => None,
                            })
                            .collect::<Vec<_>>();

                        Ok(archs)
                    }
                    Err(e) => {
                        error!(
                            error = &e as &dyn std::error::Error,
                            "failed to check image details in ecr repo"
                        );
                        Err(Error::from_ecr(e))
                    }
                }
            }
            Err(e)
                if e.as_service_error()
                    .is_some_and(|e| e.is_image_not_found_exception()) =>
            {
                Err(Error::Api(ImageNotFound.into()))
            }
            Err(e) => {
                error!(
                    error = &e as &dyn std::error::Error,
                    "failed to check for image in ecr repo"
                );
                Err(Error::from_ecr(e))
            }
        }
    }

    #[instrument(skip_all, fields(
        shuttle.project.id = project.id.as_ref(),
    ))]
    pub async fn upload_archive(&self, project: &Project, archive: Vec<u8>) -> Result<String> {
        let object = self
            .s3
            .put_object()
            .bucket(&self.config.builder_archives_bucket)
            .key(format!("{}.zip", project.id.as_ref()))
            .body(ByteStream::from(archive))
            .tagging(format!(
                "{}={}&{}={}",
                tags::USER_PROJECT,
                project.id.as_ref(),
                tags::OWNER,
                project.user_id.as_ref()
            ))
            .send()
            .await
            .map_err(|e| {
                error!(
                    error = &e as &dyn std::error::Error,
                    "failed to upload archive"
                );
                Error::from_s3(e)
            })?;

        Ok(object
            .version_id()
            .ok_or(Internal("expected version id on object"))?
            .to_owned())
    }

    #[cfg(feature = "local")]
    pub async fn create_cb_project_if_not_exists(&self, _: &Project) -> Result<()> {
        Ok(())
    }

    #[cfg(not(feature = "local"))]
    #[instrument(skip_all, fields(
        shuttle.project.id = project.id.as_ref(),
    ))]
    pub async fn create_cb_project_if_not_exists(&self, project: &Project) -> Result<()> {
        match self
            .codebuild
            .create_project()
            .name(project.id.as_ref())
            .concurrent_build_limit(crate::constants::PROJECT_CONCURRENT_BUILD_LIMIT) // TODO: increase?
            .timeout_in_minutes(30) // TODO
            .source(
                ProjectSource::builder()
                    .r#type(aws_sdk_codebuild::types::SourceType::S3)
                    .location(format!("{}/{}.zip", self.config.builder_archives_bucket, project.id.as_ref()))
                    .buildspec(
                        r#"
version: 0.2
phases:
  build:
    commands:
      - echo "This is the default buildspec added at CodeBuild creation. Deployments use a buildspec override instead."
                    "#,
                    )
                    .build()
                    .expect("valid project source"),
            )
            .service_role("CodeBuildRole")
            .environment(
                // DEFAULTS. Builds use overrides below
                ProjectEnvironment::builder()
                    .image("aws/codebuild/standard:7.0")
                    .r#type(aws_sdk_codebuild::types::EnvironmentType::LinuxContainer)
                    .compute_type(aws_sdk_codebuild::types::ComputeType::BuildGeneral1Small)
                    .privileged_mode(true)
                    .build()
                    .expect("valid project env"),
            )
            .cache(
                ProjectCache::builder()
                    .r#type(aws_sdk_codebuild::types::CacheType::NoCache)
                    .build()
                    .expect("valid project cache"),
            )
            .artifacts(
                ProjectArtifacts::builder()
                    .r#type(aws_sdk_codebuild::types::ArtifactsType::NoArtifacts)
                    .build()
                    .expect("valid project artifacts"),
            )
            .set_tags(Some(
                [
                    (tags::USER_PROJECT, project.id.as_ref()),
                    (tags::OWNER, project.user_id.as_ref()),
                ]
                .into_iter()
                .map(|(k, v)| CbTag::builder().key(k).value(v).build())
                .collect::<Vec<_>>()
            ))
            .send()
            .await
        {
            Ok(_) => {}
            Err(e)
                if e.as_service_error()
                    .is_some_and(|e| e.is_resource_already_exists_exception()) => {}
            Err(e) => {
                error!(
                    error = &e as &dyn std::error::Error,
                    "failed to create codebuild project"
                );
                return Err(Error::from_codebuild(e))
            }
        }

        Ok(())
    }

    #[cfg(feature = "local")]
    pub async fn delete_cb_project_if_exists(&self, _: &str) -> Result<()> {
        Ok(())
    }

    #[cfg(not(feature = "local"))]
    #[instrument(skip_all, fields(shuttle.project.id = project_id))]
    pub async fn delete_cb_project_if_exists(&self, project_id: &str) -> Result<()> {
        // this call is idempotent
        self.codebuild
            .delete_project()
            .name(project_id)
            .send()
            .await
            .map_err(|e| {
                error!(
                    error = &e as &dyn std::error::Error,
                    "failed to delete codebuild project"
                );
                Error::from_codebuild(e)
            })?;

        Ok(())
    }

    #[instrument(skip_all, fields(
        shuttle.project.id = project_id,
        shuttle.deployment.id = deployment_id,
        shuttle.build.id = build_id,
        shuttle.build.project.name = codebuild_project_name,
        shuttle.build.architecture = %architecture
    ))]
    #[allow(clippy::too_many_arguments)]
    pub async fn create_cb_build(
        &self,
        codebuild_project_name: &str,
        project_id: &str,
        deployment_id: &str,
        build_id: &str,
        version_id: &str,
        repository_uri: &str,
        build_args: &BuildArgs,
        architecture: BuildArchitecture,
    ) -> Result<String> {
        let mut codebuild = self
            .codebuild
            .start_build()
            .project_name(codebuild_project_name)
            .source_version(version_id)
            .source_location_override(format!(
                "{}/{}.zip",
                self.config.builder_archives_bucket, project_id
            ))
            .environment_variables_override(
                EnvironmentVariableBuilder::default()
                    .name("PROJECT_ID")
                    .value(project_id)
                    .build()
                    .map_err(Error::from_codebuild)?,
            )
            .logs_config_override(
                LogsConfig::builder()
                    .cloud_watch_logs(
                        CloudWatchLogsConfig::builder()
                            .status(aws_sdk_codebuild::types::LogsConfigStatusType::Enabled)
                            .group_name(project_id)
                            // The resulting stream name looks like 'bld_01HYENAJFP825SKZCTZCV2B4AP/a8ba52bb-7627-40f7-b07d-4ab1f5fb36dc'
                            .stream_name(build_id)
                            .build()
                            .expect("valid cw logs config"),
                    )
                    .build(),
            )
            // TODO: Pro feature increase build CPU (and on a project's first build??)
            .compute_type_override(aws_sdk_codebuild::types::ComputeType::BuildGeneral1Large)
            .privileged_mode_override(true)
            .buildspec_override(match build_args {
                BuildArgs::Rust(rust) => BuildSpecTemplateRust {
                    // chef image looks something like
                    // 111122223333.dkr.ecr.eu-west-2.amazonaws.com/cargo-chef@sha256:f2679...
                    // so take what is before the slash
                    shared_services_ecr_host: self
                        .config
                        .builder_cargo_chef_image
                        .split('/')
                        .next()
                        .unwrap(),
                    chef_image: self.config.builder_cargo_chef_image.as_str(),
                    runtime_image: self.config.builder_runtime_base_image.as_str(),
                    buildkit_image: self.config.builder_buildkit_image.as_str(),
                    build_args: rust,
                    deployment_id,
                    build_id,
                    // same logic as `shared_services_ecr_host`
                    repository_ecr_host: repository_uri.split('/').next().unwrap(),
                    repository_uri,
                }
                .render()
                .expect("template render"),
            });

        codebuild = match architecture {
            BuildArchitecture::x86_64 => codebuild
                .image_override(CODEBUILD_X86_64_IMAGE)
                .environment_type_override(
                    aws_sdk_codebuild::types::EnvironmentType::LinuxContainer,
                ),
            BuildArchitecture::arm64 => codebuild
                .image_override(CODEBUILD_ARM_64_IMAGE)
                .environment_type_override(aws_sdk_codebuild::types::EnvironmentType::ArmContainer),
        };

        let build = codebuild.send().await.map_err(|e| {
            error!(
                error = &e as &dyn std::error::Error,
                "failed to create codebuild build"
            );
            Error::from_codebuild(e)
        })?;

        Ok(build
            .build_value
            .expect("build to have a value")
            .id
            .expect("build to have an id"))
    }
}
