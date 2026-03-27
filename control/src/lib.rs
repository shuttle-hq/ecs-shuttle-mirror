pub mod acme;
pub mod api;
pub mod builder;
pub mod config;
pub mod constants;
pub mod email;
pub mod github;
pub mod logs;
pub mod metrics;
pub mod orchestrator;
pub mod provisioner;
pub mod state;
pub mod templates;

use std::{
    net::{Ipv4Addr, SocketAddr},
    time::Duration,
};

use axum::{
    extract::{OriginalUri, Path, State},
    response::Redirect,
    routing::{any, get},
    Router,
};
use axum_extra::extract::Host;
use http::StatusCode;
use orchestrator::workers::mailer::{MailEventsWorker, MailWorkerCtx};
use sqlx::{migrate::Migrator, postgres::PgConnectOptions, ConnectOptions, PgPool};
use tokio::{net::TcpListener, signal};
use tokio_util::sync::CancellationToken;

use crate::{
    api::ApiState,
    config::{DbConfig, ServiceConfig},
    metrics::gather_metrics,
    orchestrator::{
        workers::{CodeBuildStatusWorker, EcsEventsWorker},
        BackgroundHandler,
    },
    state::{users::SqsMailerClient, Database},
};

pub static MIGRATIONS: Migrator = sqlx::migrate!("./migrations");

/// Initialize the connection pool to a Postgres database.
pub async fn pgpool_init(db_config: &DbConfig) -> sqlx::Result<PgPool> {
    let conn_opts = PgConnectOptions::new()
        .host(&db_config.host)
        .port(db_config.port)
        .username(&db_config.user)
        .password(&db_config.password)
        .database(&db_config.name)
        // use 2s instead of the default 1s to not cause spam when 2 CodeBuildStatusWorkers are ping ponging the lock
        .log_slow_statements(tracing::log::LevelFilter::Warn, Duration::from_secs(2));

    let pool = PgPool::connect_with(conn_opts).await?;

    MIGRATIONS.run(&pool).await?;

    Ok(pool)
}

pub async fn start(config: ServiceConfig) {
    let pool = pgpool_init(&config.database)
        .await
        .expect("to be able to connect to the database");
    let db = Database::new(pool);

    let bg = BackgroundHandler::new();

    let api_state = ApiState::new(config.clone(), db.clone(), bg.clone()).await;

    let token = CancellationToken::new();

    let builder_worker = CodeBuildStatusWorker::new(
        (),
        db.clone(),
        &config.orchestrator.build_events_queue,
        token.clone(),
    )
    .await
    .expect("a valid CodeBuildWorker instance");

    let ecs_worker = EcsEventsWorker::new(
        (
            SqsMailerClient::new(config.email.internal_service_mailer_queue_name.clone()).await,
            api_state.github.clone(),
        ),
        db.clone(),
        &config.orchestrator.ecs_events_queue,
        token.clone(),
    )
    .await
    .expect("a valid EcsEventsWorker instance");

    let mail_worker = MailEventsWorker::new(
        MailWorkerCtx::new(&config.secrets, config.orchestrator.shuttle_env),
        db.clone(),
        &config.email.internal_service_mailer_queue_name,
        token.clone(),
    )
    .await
    .expect("a valid MailEventsWorker instance");

    tokio::spawn(builder_worker.handle_events());
    tokio::spawn(ecs_worker.handle_events());
    tokio::spawn(mail_worker.handle_events());

    let router = api_state.into_router(config.api.cors_suffix_override);

    let addr = SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), config.api.port);
    tracing::info!("Serving Control API on http://{}", addr);
    let control_server = axum::serve(TcpListener::bind(&addr).await.unwrap(), router)
        .with_graceful_shutdown(shutdown_signal());

    tokio::select! {
        metrics = serve_metrics(config.api.metrics_port) => {
            if let Err(error) = metrics {
                tracing::error!(
                    error = &error as &dyn std::error::Error,
                    "error while shutting down metrics server"
                );
            }
        }
        acme = serve_acme(acme_router(db.clone()), config.acme.http_port) => {
            if let Err(error) = acme {
                tracing::error!(
                    error = &error as &dyn std::error::Error,
                    "error while shutting down acme server"
                );
            }
        }
        control = control_server => {
            if let Err(error) = control {
                tracing::error!(
                    error = &error as &dyn std::error::Error,
                    "error while shutting down control server"
                );
            }
        }
    }

    tracing::info!("axum shutdown, waiting for completion of pending background tasks ...");
    token.cancel();
    bg.shutdown().await;
    tracing::info!("all background tasks done, shutting down");
}

pub async fn serve_metrics(port: u16) -> std::io::Result<()> {
    let router = Router::new().route("/metrics", get(gather_metrics));

    let addr = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port);
    tracing::info!("Serving Prometheus metrics at: http://{addr}");
    axum::serve(TcpListener::bind(&addr).await.unwrap(), router)
        .with_graceful_shutdown(shutdown_signal())
        .await
}

pub fn acme_router(db: Database) -> Router {
    Router::new()
        // respond to ACME HTTP-01 challenges
        .route(
            "/.well-known/acme-challenge/{*rest}",
            any(
                |State(db): State<Database>, Path(value): Path<String>| async move {
                    tracing::info!(%value, "responding to acme challenge");
                    match db.get_acme_challenge(&value).await {
                        Ok(Some(chall)) => Ok(chall.key_auth),
                        Ok(None) => {
                            tracing::warn!(%value, "didn't find acme challenge");
                            Err(StatusCode::NOT_FOUND)
                        }
                        Err(err) => {
                            tracing::error!(
                                error = &err as &dyn std::error::Error,
                                %value,
                                "failed to find acme challenge"
                            );
                            Err(StatusCode::INTERNAL_SERVER_ERROR)
                        }
                    }
                },
            ),
        )
        // upgrade all other requests to HTTPS
        .fallback(|host: Host, og_uri: OriginalUri| async move {
            Redirect::permanent(&format!("https://{}{}", host.0, og_uri.0))
        })
        .with_state(db)
}

pub async fn serve_acme(router: Router, port: u16) -> std::io::Result<()> {
    let addr = SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), port);
    tracing::info!("Serving ACME handler at: http://{addr}");
    axum::serve(TcpListener::bind(&addr).await.unwrap(), router)
        .with_graceful_shutdown(shutdown_signal())
        .await
}

async fn shutdown_signal() {
    let ctrl_c = async {
        signal::ctrl_c()
            .await
            .expect("failed to install Ctrl+C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        signal::unix::signal(signal::unix::SignalKind::terminate())
            .expect("failed to install signal handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}
