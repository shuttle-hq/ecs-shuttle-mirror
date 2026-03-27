pub mod error;
pub mod extractors;
pub mod handlers;

use std::{
    borrow::Cow,
    str::FromStr,
    sync::{Arc, OnceLock},
    time::Duration,
};

use axum::{
    body::Body,
    extract::{DefaultBodyLimit, MatchedPath},
    handler::Handler,
    middleware::from_extractor_with_state,
    response::IntoResponse,
    routing::{delete, get, post, put},
    Router,
};
use http::{
    header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE},
    request, HeaderName, HeaderValue, Request,
};
use jsonwebtoken::EncodingKey;
use sendgrid::v3::Sender;
use shuttle_backends_internal::metrics::TraceLayer;
use shuttle_common::{constants::headers::X_CARGO_SHUTTLE_VERSION, models::error::ApiError};
use tower_http::{
    cors::{AllowOrigin, Any, CorsLayer},
    timeout::TimeoutLayer,
    validate_request::ValidateRequestHeaderLayer,
};
use tracing::field;
use utoipa::{openapi::OpenApi as OpenApiDoc, OpenApi};
use utoipa_axum::{router::OpenApiRouter, routes};
use utoipa_rapidoc::RapiDoc;

use crate::{
    acme::AcmeClient,
    builder::BuilderApi,
    config::{ServiceConfig, ShuttleEnv},
    constants::users::GITHUB_APP_SYSTEM_USER_ID,
    github::GitHubApi,
    logs::LogsApi,
    orchestrator::{BackgroundHandler, Orchestrator},
    provisioner::{AwsRdsService, Provisioner, SharedPostgresService},
    state::{
        types::{
            BuildId, CertId, DeploymentId, DeviceAuthToken, InviteId, ProjectId, ResourceId,
            TeamId, UserId,
        },
        users::{SqsMailerClient, UserManager},
        Database,
    },
};

/// Bump this when we drop support for certain CLI versions (cargo_shuttle lib).
pub const MIN_CARGO_SHUTTLE_VERSION: &str = "0.52.0";
pub static MIN_CARGO_SHUTTLE_VERSION_SEMVER: OnceLock<semver::Version> = OnceLock::new();
/// Bump this when we drop support for certain shuttle_runtime versions.
pub const MIN_SHUTTLE_RUNTIME_VERSION: &str = "0.50.0";
pub static MIN_SHUTTLE_RUNTIME_VERSION_SEMVER: OnceLock<semver::Version> = OnceLock::new();

const ARCHIVE_UPLOAD_BODY_LIMIT: usize = 100_000_000;

pub static X_SHUTTLE_CONSOLE_VERSION: HeaderName =
    HeaderName::from_static("x-shuttle-console-version");

#[derive(utoipa::OpenApi)]
#[openapi(
    info(
        title = "Shuttle API",
        version = "0.1.0-alpha",
        description = "An OpenAPI 3.1 specification of the Shuttle public API",
        terms_of_service = "https://shuttle.dev/terms",
        contact(
            name = "Shuttle Support",
            url = "https://docs.shuttle.dev/support/support",
            email = "support@shuttle.dev",
        ),
    ),
    external_docs(url = "https://docs.shuttle.dev/"),
    components(schemas(
        DeviceAuthToken,
        UserId,
        ProjectId,
        ResourceId,
        TeamId,
        BuildId,
        CertId,
        InviteId,
        DeploymentId,
    ))
)]
pub struct ShuttleApiDoc;

#[derive(Clone)]
pub struct ApiState {
    orchestrator: Arc<Orchestrator>,
    db: Database,
    builder_api: Arc<BuilderApi>,
    logs_api: Arc<LogsApi>,
    provisioner: Arc<Provisioner>,
    bg: Arc<BackgroundHandler>,
    wildcard_fqdn: Cow<'static, str>,
    users: Arc<UserManager>,
    acme: Arc<AcmeClient>,
    posthog: Option<Arc<async_posthog::Client>>,
    shuttle_env: ShuttleEnv,
    // Only used for emails not sent over the SQS mailer queue
    email_client: Arc<Sender>,
    pub github: Arc<GitHubApi>,
}

impl ApiState {
    pub async fn new(config: ServiceConfig, db: Database, bg: BackgroundHandler) -> Self {
        let email = Sender::new(config.secrets.sendgrid_api_token.clone(), None);
        let sqs_mailer_client =
            SqsMailerClient::new(config.email.internal_service_mailer_queue_name.clone()).await;
        let stripe = stripe::Client::new(config.secrets.stripe_secret_key);
        let auth0_client = auth0_client::Auth0Client::new(
            &config.secrets.auth0_creds_id,
            &config.secrets.auth0_creds_secret,
            &config.secrets.auth0_domain,
            &config.secrets.auth0_audience,
        );
        let users = UserManager::new(db.clone(), stripe, auth0_client, sqs_mailer_client);

        let builder_api = BuilderApi::new(config.builder).await;
        let logs_api = LogsApi::new(db.clone()).await;

        let orchestrator = Arc::new(
            Orchestrator::new(config.orchestrator.clone(), db.clone(), bg.clone(), None)
                .await
                .expect("orchestrator to build"),
        );

        let shared_pg_service = SharedPostgresService::new(config.shared_pg)
            .await
            .expect("should be able to connect to shared PG instance");

        let aws_rds_service = AwsRdsService::new(config.aws_rds)
            .await
            .expect("should be able to connect to shared PG instance");

        let provisioner =
            Provisioner::new(aws_rds_service, db.clone(), shared_pg_service, bg.clone());

        rustls::crypto::ring::default_provider()
            .install_default()
            .expect("Failed to install crypto provider");

        let acme = AcmeClient::new(
            db.clone(),
            config.acme.creds_json,
            #[cfg(feature = "local")]
            config.acme.directory_api_url.as_str(),
            orchestrator.clone(),
        )
        .await;

        let posthog = config
            .posthog
            .posthog_api_key
            // don't use key if empty
            .and_then(|key| (!key.is_empty()).then_some(key))
            .map(|key| {
                tracing::info!("Using posthog client");
                async_posthog::client(async_posthog::ClientOptions::new(
                    key,
                    config.posthog.posthog_api_url,
                    Duration::from_millis(config.posthog.posthog_api_timeout_ms),
                ))
            });

        let github_deployer_uri = db
            .get_project_http_uris(
                &ProjectId::from_str(&config.github.github_deployer_project_id)
                    .expect("valid github deployer project id"),
                false,
            )
            .await
            .expect("valid db query")
            .into_iter()
            .next();
        let github_deployer_key = db
            .get_bare_user_by_id(
                &UserId::from_str(GITHUB_APP_SYSTEM_USER_ID).expect("valid user id"),
            )
            .await
            .expect("valid db query")
            .map(|u| u.key.expose().to_owned());
        let github = GitHubApi {
            app_id: config.github.github_app_id.into(),
            app_url_name: config.github.github_app_url_name.into(),
            private_key: if cfg!(feature = "local") {
                EncodingKey::from_secret(&[])
            } else {
                EncodingKey::from_rsa_pem(config.github.github_app_private_key.as_bytes())
                    .expect("valid github private key")
            },
            webhook_secret: config.github.github_app_webhook_secret.into(),
            shuttle_env: config.orchestrator.shuttle_env,
            github_deployer_config: github_deployer_uri
                .and_then(|u| github_deployer_key.map(|k| (u, k))),
        };

        Self {
            db,
            orchestrator,
            builder_api: Arc::new(builder_api),
            logs_api: Arc::new(logs_api),
            provisioner: Arc::new(provisioner),
            bg: Arc::new(bg),
            wildcard_fqdn: Cow::Owned(config.orchestrator.user_projects_public_fqdn),
            users: Arc::new(users),
            acme: Arc::new(acme),
            posthog: posthog.map(Arc::new),
            shuttle_env: config.orchestrator.shuttle_env,
            email_client: Arc::new(email),
            github: Arc::new(github),
        }
    }

    /// This fn is separate so that an OpenApiDoc can easily be accessed from tests
    fn router_inner() -> (Router<ApiState>, OpenApiDoc) {
        // Wildcard importing all handlers here makes "Go to References"
        // more convenient :), and we dodge a bunch of merge conflicts in the import block
        use crate::api::handlers::*;

        // Construct an Axum router and OpenApi spec based on axum handlers decorated with `#[utoipa::path]`
        let (router, openapi): (Router<ApiState>, OpenApiDoc) =
            OpenApiRouter::with_openapi(ShuttleApiDoc::openapi())
                // NOTE: There must be one `routes!` call per path matcher,
                //       since it combines the handlers into the same MethodRouter,
                //       which only covers one path match.
                //       Remember: the order of path matchers still matter.
                // PROJECTS
                .routes(routes!(project_list, create_project))
                .routes(routes!(project_status, update_project, delete_project))
                .routes(routes!(update_project_config))
                .routes({
                    // workaround for applying a layer to an individual route when using `routes!`
                    let mut upload_archive_layered = routes!(upload_archive);
                    upload_archive_layered.2 = upload_archive_layered
                        .2
                        .route_layer(DefaultBodyLimit::max(ARCHIVE_UPLOAD_BODY_LIMIT));
                    upload_archive_layered
                })
                .routes(routes!(check_project_name))
                .routes(routes!(get_project_limits))
                .routes(routes!(
                    deployment_list,
                    create_deployment,
                    stop_all_deployments,
                ))
                .routes(routes!(
                    get_project_telemetry_config,
                    update_project_telemetry_config,
                ))
                .routes(routes!(delete_project_telemetry_config))
                .routes(routes!(deployment_current))
                .routes(routes!(deployment_status))
                .routes(routes!(check_redeploy, create_redeploy))
                .routes(routes!(get_deployment_logs))
                .routes(routes!(get_project_resources))
                .routes(routes!(
                    get_project_certificates,
                    post_project_certificate,
                    delete_project_certificate,
                ))
                // USERS
                .routes(routes!(get_self))
                .routes(routes!(get_account_limits))
                .routes(routes!(user_usage))
                // TEAMS
                // TODO: future endpoints
                // /teams : post(create_team)
                // /teams/{team_id} : get(get_team).delete(delete_team)
                .routes(routes!(get_teams))
                .routes(routes!(get_team_members, post_team_member))
                .routes(routes!(delete_team_member))
                .routes(routes!(get_claim_team_invite))
                .routes(routes!(delete_team_invite))
                // CLI AUTH
                .routes(routes!(get_device_auth_websocket))
                .routes(routes!(post_device_auth_token))
                .split_for_parts();

        // ADMIN
        let (admin_router, admin_openapi): (Router<ApiState>, OpenApiDoc) =
            OpenApiRouter::with_openapi(ShuttleApiDoc::openapi())
                .routes(routes!(post_account))
                .routes(routes!(put_account_tier))
                // TODO: Move more admin endpoints here
                .split_for_parts();
        // Add admin endpoints to router
        let router = router.merge(admin_router);
        // Only add admin endpoints to the OpenAPI doc on local builds
        let openapi = if cfg!(any(test, feature = "local")) {
            openapi.merge_from(admin_openapi)
        } else {
            openapi
        };

        (router, openapi)
    }

    /// temporary fix for https://github.com/juhaku/utoipa/issues/1326
    fn fix_openapi_fieldname(openapi: OpenApiDoc) -> serde_json::Value {
        serde_json::from_str::<serde_json::Value>(
            &serde_json::to_string(&openapi)
                .unwrap()
                .replace("operation_id", "operationId"),
        )
        .unwrap()
    }

    pub fn into_router(self, cors_suffix_override: Option<String>) -> Router {
        // Wildcard importing all handlers here makes "Go to References"
        // more convenient :), and we dodge a bunch of merge conflicts in the import block
        use crate::api::handlers::*;

        let (router, openapi) = Self::router_inner();
        // These endpoints don't (yet) need to be in the OpenAPI doc, so add them to the router in the normal way
        let router = router
            .route("/admin/certificates", get(get_old_certificates))
            .route(
                "/admin/certificates/renew/{cert_id}",
                put(put_renew_old_certificate),
            )
            .route(
                "/admin/log-retention",
                get(get_projects_for_retention_policy),
            )
            .route(
                "/admin/log-retention/{project_id}",
                put(put_log_retention_policy),
            )
            .route("/admin/users/everything", get(get_user_everything))
            .route("/admin/users/auth0/{auth0_id}", get(get_user_by_auth0_id))
            .route(
                "/admin/users/protrial-downgrade",
                get(users_for_protrial_downgrade),
            )
            .route(
                "/admin/users/protrial-downgrade/{user_id}",
                put(downgrade_user_to_community),
            )
            .route("/admin/users/{user_id}", get(get_user).delete(delete_user))
            .route(
                "/admin/users/{user_id}/suspend",
                put(suspend_user).delete(unsuspend_user),
            )
            .route("/admin/users/{user_id}/subscribe", post(post_subscription))
            .route(
                "/admin/users/{user_id}/subscribe/{subscription_id}",
                delete(delete_subscription),
            )
            .route("/admin/gc/free/{days}", get(get_gc_free_tier))
            .route("/admin/gc/shuttlings/{minutes}", get(get_gc_shuttlings))
            .route(
                "/admin/gc/stop-inactive-project/{project_id}",
                put(stop_inactive_project),
            )
            .route(
                "/admin/feature-flag/{entity}/{flag}",
                put(put_or_delete_feature_flag).delete(put_or_delete_feature_flag),
            )
            .route(
                "/admin/projects/{project_id}/raw-data",
                get(get_all_project_data),
            )
            .route(
                "/admin/projects/{project_id}/alb",
                put(upgrade_project_to_alb_and_redeploy),
            );

        // LEGACY paths that can be skipped in the OpenAPI doc
        let router = router
            // TODO: phase this out in a future minimum cli version bump
            .route(
                "/projects/{project}/deployments/archives",
                post(upload_archive.layer(DefaultBodyLimit::max(ARCHIVE_UPLOAD_BODY_LIMIT))),
            );

        // OTHER paths that for some reason should not be in OpenAPI doc
        let router = router
            // exclusive to admins and project secrets
            .route(
                "/projects/{project}/config/otel-collector",
                get(get_project_otel_collector_config),
            )
            // exclusive to project secrets + highly likely to be reworked
            .route("/projects/{project}/resources", post(provision_resource))
            // will be reworked when moved to env vars
            .route(
                "/projects/{project}/resources/secrets/keys",
                delete(delete_project_secret_keys),
            )
            // highly likely to be reworked
            .route(
                "/projects/{project}/resources/secrets",
                get(get_project_secrets)
                    // temporary solution to this path blocking the DELETE method below for secrets
                    // TODO: this will be solved when secrets/env vars are reworked
                    .delete(delete_project_secrets)
                    // temporary PoC endpoint for setting secrets, will be moved to an "env vars" feature.
                    .patch(patch_project_secrets),
            )
            // highly likely to be reworked
            .route(
                "/projects/{project}/resources/{resource_type}",
                delete(delete_project_resource),
            )
            // likely to be reworked
            .route(
                "/projects/{project}/resources/{resource_type}/dump",
                get(dump_project_resource),
            )
            // deprecated
            .route("/projects/{project}/logs", get(get_project_logs))
            // messes up schemathesis contract testing, also likely getting reworked
            .route("/users/reset-api-key", put(put_user_reset_key))
            // called by console when connecting a Shuttle User to Github Account
            .route("/github-installations/new", get(new_connect_github_session))
            // called by user's browser when Github Account was connected
            .route(
                "/github-installations/complete",
                get(complete_connect_github_session),
            )
            // called by console to generate a repo from a template
            .route("/github-installations/generate", post(post_generate_repo))
            // called by console to check installed gh accounts and repos
            .route("/github-installations", get(get_github_installations))
            // called by console to link repos to projects
            .route(
                "/projects/{project}/github-repo",
                post(post_project_github_repo).delete(delete_project_github_repo),
            )
            // called by console to configure branches for auto-deployments
            .route(
                "/projects/{project}/github-repo/branch",
                put(put_project_github_repo_branch).delete(delete_project_github_repo_branch),
            )
            // called by console to list branches for selection
            .route(
                "/projects/{project}/github-repo/branches",
                get(get_project_github_repo_branches),
            )
            // called by console to manually deploy a branch
            .route(
                "/projects/{project}/deployments/from-github",
                post(post_create_deployment_from_github),
            )
            // github webhook events from github app
            .route("/_github/webhook", post(github_webhook_handler));

        // Expose a copy of all routes under /admin/... to allow keeping admin calls separate from user calls in ALB logs.
        // TODO: Remove non-system admin endpoints from public API surface. Then, these nested routes are no longer needed.
        let router_copy_for_admin = router.clone().route_layer(
            // This allows only admins and system users to *attempt to* access these duplicated routes.
            // The route handlers themselves make sure that the calling admin/system user has access to the endpoint.
            from_extractor_with_state::<extractors::AdminUser<extractors::OrAnySystemUser>, Self>(
                self.clone(),
            ),
        );
        let router = router.nest("/admin", router_copy_for_admin);

        // Mount openapi and UI on non-production environments
        let router = if self.shuttle_env != ShuttleEnv::Production {
            let openapi = Self::fix_openapi_fieldname(openapi);
            router
                .route("/openapi.json", get(async move || axum::Json(openapi)))
                .merge(RapiDoc::new("/openapi.json").path("/rapidoc"))
        } else {
            router
        };

        // CORS
        let router = router.layer(
            CorsLayer::new()
                // methods, headers, origins, and age that the Console uses
                .allow_methods(Any)
                .allow_headers(vec![
                    AUTHORIZATION,
                    CONTENT_TYPE,
                    ACCEPT,
                    X_SHUTTLE_CONSOLE_VERSION.clone(),
                ])
                .max_age(Duration::from_secs(60) * 10)
                .allow_origin(match cors_suffix_override {
                    Some(suffix) if !suffix.is_empty() => AllowOrigin::predicate(
                        move |origin: &HeaderValue, _parts: &request::Parts| {
                            origin.as_bytes().ends_with(suffix.as_bytes())
                        },
                    ),
                    _ => {
                        AllowOrigin::predicate(
                            move |origin: &HeaderValue, _parts: &request::Parts| {
                                [
                                    // known suffixes
                                    "console.shuttle.dev".as_bytes(),
                                    "console.dev.shuttle.dev".as_bytes(),
                                    "getsynth.vercel.app".as_bytes(),
                                    "localhost:3001".as_bytes(),
                                ]
                                .iter()
                                .any(|suffix| origin.as_bytes().ends_with(suffix))
                            },
                        )
                    }
                }),
        );

        // GLOBAL LAYERS + STATE
        let router = router
            // Deny requests from outdated Shuttle CLIs.
            // Requests without a valid header are let through.
            .layer(ValidateRequestHeaderLayer::custom(
                |request: &mut Request<Body>| match request
                    .headers()
                    .get(&X_CARGO_SHUTTLE_VERSION)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| semver::Version::from_str(v).ok())
                {
                    Some(version) if version
                    < *MIN_CARGO_SHUTTLE_VERSION_SEMVER
                        .get_or_init(|| semver::Version::from_str(MIN_CARGO_SHUTTLE_VERSION).unwrap()) =>
                            Err(ApiError::forbidden(
                                format!(
                                    "Your Shuttle CLI is outdated ({version}). Please upgrade to {MIN_CARGO_SHUTTLE_VERSION} or higher with `shuttle upgrade`."
                                )
                            )
                            .into_response()),
                    _ => Ok(()),
                },
            ))
            .layer(
                TraceLayer::new(|req| {
                    let request_span = tracing::info_span!(
                        "request",
                        otel.kind = "Server",
                        // Fields used by Datadog
                        http.uri = %req.uri(),
                        http.route = field::Empty,
                        http.method = %req.method(),
                        http.status_code = field::Empty,
                        // Shuttle fields that extractors can set
                        shuttle.user_source = field::Empty,
                        shuttle.user.id = field::Empty,
                        shuttle.user.auth0_id = field::Empty,
                        shuttle.user.tier = field::Empty,
                        shuttle.project.id = field::Empty,
                        shuttle.project.name = field::Empty,
                        // optionally captured here in the layer
                        shuttle.cli.version = field::Empty,
                        shuttle.console.version = field::Empty,
                    );

                    // Only set the route field if the request route matches any of our router
                    // endpoints.
                    if let Some(path) = req.extensions().get::<MatchedPath>() {
                        request_span.record("http.route", path.as_str());
                    }
                    if let Some(version_string) = req
                        .headers()
                        .get(&X_CARGO_SHUTTLE_VERSION)
                        .and_then(|v| v.to_str().ok())
                    {
                        request_span.record("shuttle.cli.version", version_string);
                    }
                    if let Some(version_string) = req
                        .headers()
                        .get(&X_SHUTTLE_CONSOLE_VERSION)
                        .and_then(|v| v.to_str().ok())
                    {
                        request_span.record("shuttle.console.version", version_string);
                    }

                    request_span
                })
                .with_propagation()
                .build(),
            )
            .with_state(self)
            // add this after the trace layer to not spam logs
            .route("/.healthz", get(|| async {}))
            .layer(TimeoutLayer::new(Duration::from_secs(120)));

        router
    }

    /// For use in integration tests
    #[cfg(any(test, feature = "integration-tests"))]
    pub async fn for_tests(config: ServiceConfig, db: Option<Database>) -> anyhow::Result<Self> {
        let db = match db {
            Some(database) => database,
            None => Database::new(crate::pgpool_init(&config.database).await?),
        };

        let bg = BackgroundHandler::new();

        let orchestrator = Arc::new(
            Orchestrator::new(config.orchestrator.clone(), db.clone(), bg.clone(), None).await?,
        );
        Ok(Self {
            wildcard_fqdn: Cow::Owned(config.orchestrator.user_projects_public_fqdn.clone()),
            orchestrator: orchestrator.clone(),
            db: db.clone(),
            builder_api: Arc::new(BuilderApi::new(config.builder).await),
            logs_api: Arc::new(LogsApi::new(db.clone()).await),
            provisioner: Arc::new(Provisioner::new(
                AwsRdsService::new(config.aws_rds).await?,
                db.clone(),
                SharedPostgresService::new(config.shared_pg).await?,
                bg.clone(),
            )),
            bg: Arc::new(bg),
            users: Arc::new(UserManager::new(
                db.clone(),
                stripe::Client::new(config.secrets.stripe_secret_key),
                auth0_client::Auth0Client::new("", "", "", ""),
                SqsMailerClient::new(config.email.internal_service_mailer_queue_name).await,
            )),
            acme: Arc::new(
                AcmeClient::new(
                    db.clone(),
                    config.acme.creds_json,
                    #[cfg(feature = "local")]
                    config.acme.directory_api_url.as_str(),
                    orchestrator,
                )
                .await,
            ),
            posthog: None,
            shuttle_env: ShuttleEnv::Testing,
            email_client: Arc::new(Sender::new("".to_owned(), None)),
            github: Arc::new(GitHubApi {
                app_id: 1000.into(),
                app_url_name: "".into(),
                private_key: EncodingKey::from_secret(&[]),
                webhook_secret: "".into(),
                shuttle_env: ShuttleEnv::Testing,
                github_deployer_config: None,
            }),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dump_openapi_doc() {
        let openapi = ApiState::router_inner().1;
        let openapi = ApiState::fix_openapi_fieldname(openapi);
        let json = serde_json::to_string_pretty(&openapi).unwrap();
        std::fs::write("../openapi.json", json).unwrap();
    }
}
