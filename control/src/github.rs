use std::{borrow::Cow, str::FromStr};

use http::StatusCode;
use jsonwebtoken::EncodingKey;
use octocrab::{
    models::{
        repos::{Branch, RepoCommit},
        AppId, InstallationId, InstallationToken, Repository, Status, StatusState,
    },
    params::apps::CreateInstallationAccessToken,
    Octocrab,
};
use shuttle_backends_internal::key::ApiKey;
use shuttle_common::models::{
    error::ApiError,
    github::{GithubDeployerDeployRequest, GithubInstallationGenerateRepoRequest},
};

use crate::{
    api::error::Internal,
    config::ShuttleEnv,
    state::types::{DeploymentId, ProjectId},
};

#[derive(thiserror::Error, Debug)]
pub enum Error {
    #[error("GitHub API error: {0}")]
    GitHub(#[from] octocrab::Error),
    #[error("JWT error: {0}")]
    JWT(#[from] jsonwebtoken::errors::Error),
    #[error(transparent)]
    Internal(#[from] Internal<'static>),
    #[error("Deployment error: {0}")]
    Deployment(String),
}

impl From<Error> for ApiError {
    fn from(value: Error) -> Self {
        match value {
            Error::GitHub(e) => match e {
                octocrab::Error::GitHub { source, .. } => {
                    // Return valid GitHub API errors to user
                    ApiError::new(source.message, source.status_code)
                }
                _ => ApiError::internal_safe("GitHub-related error", e),
            },
            Error::JWT(e) => ApiError::internal_safe("GitHub JWT error", e),
            Error::Internal(e) => e.into(),
            Error::Deployment(e) => ApiError::new(e, StatusCode::BAD_REQUEST),
        }
    }
}

pub struct GitHubApi {
    pub app_id: AppId,
    pub app_url_name: Cow<'static, str>,
    pub private_key: EncodingKey,
    pub webhook_secret: Cow<'static, str>,
    pub shuttle_env: ShuttleEnv,
    /// Uri and api key for requesting github deployments. Will error on requests if these are not configured.
    pub github_deployer_config: Option<(String, ApiKey)>,
}

impl GitHubApi {
    #[cfg(any(test, feature = "integration-tests"))]
    pub fn for_tests() -> Self {
        Self {
            app_id: 0.into(),
            app_url_name: "".into(),
            private_key: EncodingKey::from_secret(&[]),
            webhook_secret: "".into(),
            shuttle_env: ShuttleEnv::Testing,
            github_deployer_config: None,
        }
    }

    // Future improvement:
    //  - Cache the JWT for up to up to 8 minutes (token is created with 9 minutes of validity)
    //  - Keep the installation token for each (installation_id, repo_name) pair in a cache until it has expired
    #[tracing::instrument(skip_all, fields(
        shuttle.gh_installation.id = %installation_id,
    ))]
    pub async fn get_installation_token(
        &self,
        installation_id: InstallationId,
        // Add repo name if scope of token should be reduced to only this repo
        repo_name: Option<&str>,
    ) -> Result<InstallationToken, Error> {
        let jwt = octocrab::auth::create_jwt(self.app_id, &self.private_key)?;
        let jwt_client = Octocrab::builder().personal_token(jwt).build()?;
        // The true access tokens url can be looked up like this, but it is skipped for speed
        // let installation = jwt_client.apps().installation(installation_id).await?;
        // let access_token_url = installation
        //     .access_tokens_url
        //     .as_ref()
        //     .ok_or(Internal("expected installation to have access token url"))?;
        let access_token_url = format!(
            "https://api.github.com/app/installations/{}/access_tokens",
            installation_id
        );
        let mut create_access_token = CreateInstallationAccessToken::default();
        if let Some(repo_name) = repo_name {
            create_access_token.repositories = vec![repo_name.to_string()];
        }
        let token: InstallationToken = jwt_client
            .post(access_token_url, Some(&create_access_token))
            .await?;

        Ok(token)
    }

    pub async fn get_installation_client(
        &self,
        installation_id: InstallationId,
        // Add repo name if scope of token should be reduced to only this repo
        repo_name: Option<&str>,
    ) -> Result<(Octocrab, InstallationToken), Error> {
        let token = self
            .get_installation_token(installation_id, repo_name)
            .await?;
        let authed_client = octocrab::OctocrabBuilder::new()
            .personal_token(token.token.as_str())
            .build()?;

        Ok((authed_client, token))
    }

    #[allow(clippy::too_many_arguments)]
    #[tracing::instrument(skip_all, fields(
        github.repo.owner = %owner,
        github.repo.name = %repo,
        ?status,
    ))]
    pub async fn update_github_commit_status(
        &self,
        client: &Octocrab,
        owner: &str,
        repo: &str,
        r#ref: &str,
        status: StatusState,
        description: &str,
        url: &str,
    ) -> Result<Status, Error> {
        Ok(client
            .repos(owner, repo)
            .create_status(r#ref.to_owned(), status)
            .context(format!(
                "Shuttle{}",
                match self.shuttle_env {
                    ShuttleEnv::Production => "".to_owned(),
                    e => format!(" ({})", e.to_terraform_str()),
                }
            ))
            .description(description.to_owned())
            .target(url.to_owned())
            .send()
            .await?)
    }

    pub fn make_console_status_url(
        &self,
        project_id: &ProjectId,
        depl_id: Option<&DeploymentId>,
    ) -> String {
        format!(
            "{}/project/{}{}",
            self.shuttle_env.console_base_url(),
            project_id,
            if let Some(depl_id) = depl_id {
                format!("/deployments/{}", depl_id)
            } else {
                "".to_owned()
            }
        )
    }

    #[tracing::instrument(skip_all, fields(
        shuttle.gh_installation.id = req.installation_id,
        github.repo.owner = %req.owner,
        github.repo.name = %req.repo_name,
    ))]
    pub async fn generate_repo_from_template(
        &self,
        client: &Octocrab,
        req: &GithubInstallationGenerateRepoRequest,
    ) -> Result<Repository, Error> {
        // TODO: switch to manual call to deserialise as full repo model?
        let repos = client.repos(&req.template_owner, &req.template_name);
        let mut generate = repos.generate(&req.repo_name).owner(&req.owner);
        if let Some(ref description) = req.description {
            generate = generate.description(description);
        }
        if let Some(include_all_branches) = req.include_all_branches {
            generate = generate.include_all_branches(include_all_branches);
        }
        if let Some(private) = req.private {
            generate = generate.private(private);
        }

        Ok(generate.send().await?)
    }

    #[tracing::instrument(skip_all, fields(
        shuttle.project.id = %req.project_id,
        github.repo.owner = %req.owner,
        github.repo.name = %req.repo,
    ))]
    pub async fn deploy_repo(
        &self,
        req: GithubDeployerDeployRequest,
    ) -> Result<DeploymentId, Error> {
        let Some((uri, key)) = self.github_deployer_config.as_ref() else {
            return Err(Internal("No github deployer found").into());
        };

        let res = reqwest::Client::new()
            .post(format!("{uri}/deploy"))
            .bearer_auth(key.as_ref())
            .header("content-type", "application/json")
            .body(serde_json::to_vec(&req).map_err(|_| Internal("serialize gh deploy req"))?)
            .send()
            .await
            .map_err(|_| Internal("github deploy request error"))?;
        let status = res.status();
        let body_text = res
            .text()
            .await
            .map_err(|_| Internal("github deploy request error"))?;
        if !status.is_success() {
            return Err(Error::Deployment(body_text));
        }

        Ok(DeploymentId::from_str(&body_text)
            .map_err(|_| Internal("expected deployment id in response"))?)
    }

    #[tracing::instrument(skip_all, fields(
        github.repo.owner = %owner,
        github.repo.name = %repo,
        github.repo.branch = %branch,
    ))]
    pub async fn get_commit_info(
        &self,
        client: &Octocrab,
        owner: &str,
        repo: &str,
        branch: &str,
    ) -> Result<RepoCommit, Error> {
        Ok(client.commits(owner, repo).get(branch).await?)
    }

    /// Gets the first 100 branches
    #[tracing::instrument(skip_all, fields(
        github.repo.owner = %owner,
        github.repo.name = %repo,
    ))]
    pub async fn list_branches(
        &self,
        client: &Octocrab,
        owner: &str,
        repo: &str,
    ) -> Result<Vec<Branch>, Error> {
        Ok(client
            .repos(owner, repo)
            .list_branches()
            .per_page(100)
            .send()
            .await?
            .items)
    }
}
