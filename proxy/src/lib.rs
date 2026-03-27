mod args;
mod db;
mod healthz;
mod monitoring;
mod proxy;
mod resolver;
mod tls_proxy;

use std::{sync::Arc, time::Duration};

use aws_config::{timeout::TimeoutConfig, BehaviorVersion};
use aws_sdk_servicediscovery::Client as ServiceDiscoveryClient;
use clap::Parser;
use pingora::{
    listeners::tls::TlsSettings, prelude::Opt, protocols::TcpKeepalive,
    server::Server as PingoraServer, services::listening::Service,
};
use shuttle_backends_internal::{
    models::certs::ChainAndPrivateKey, tracing::setup_tracing, Backend,
};
use sqlx::postgres::PgConnectOptions;
use tokio::sync::oneshot;
use tracing::info;

use crate::{
    args::Args,
    db::Database,
    healthz::TcpHealthzService,
    proxy::EcsProxy,
    resolver::{caching::CachingHostResolver, cloudmap::CloudmapHostResolver},
    tls_proxy::TlsResolver,
};

pub fn start() {
    let (sender, receiver) = oneshot::channel::<()>();

    let _handle = std::thread::Builder::new()
        .name("tracing".into())
        .spawn(move || {
            // don't drop the rt
            let rt = tokio::runtime::Runtime::new().unwrap();

            rt.block_on(async move {
                setup_tracing(tracing_subscriber::registry(), Backend::Proxy);

                tracing::info!("started tracing subscriber with otel exporter in tokio rt");

                sender
                    .send(())
                    .expect("failed to send ready signal from tracing thread");

                // keep this runtime running, so that the otel exporter keeps running
                std::future::pending::<()>().await;
            });
        })
        .unwrap();

    let rt = tokio::runtime::Runtime::new().unwrap();

    if rt.block_on(receiver).is_err() {
        panic!("unable to receive tracing readiness signal")
    }

    let args = Args::parse();
    info!(args = ?args, "Starting proxy");

    let pingora_opts = Opt {
        conf: Some(args.pingora_conf),
        ..Default::default()
    };
    let mut server = PingoraServer::new(pingora_opts).expect("Cannot start Pingora server");
    server.bootstrap();

    // Attach the Prometheus service
    let mut prometheus_service = Service::prometheus_http_service();

    let prometheus_address = format!("0.0.0.0:{}", args.metrics_port);
    info!("Serving prometheus metrics on address {prometheus_address}");

    prometheus_service.add_tcp(&prometheus_address);
    server.add_service(prometheus_service);

    let rt = tokio::runtime::Runtime::new().unwrap();

    let aws_config = rt.block_on(
        aws_config::defaults(BehaviorVersion::latest())
            .timeout_config(
                TimeoutConfig::builder()
                    // Increase the connection timeout
                    // See https://github.com/awslabs/aws-sdk-rust/issues/871#issuecomment-1690842996
                    .connect_timeout(Duration::from_secs(10))
                    .build(),
            )
            .load(),
    );

    let conn_opts = PgConnectOptions::new()
        .host(&args.db.host)
        .port(args.db.port)
        .username(&args.db.user)
        .password(&args.db.password)
        .database(&args.db.name);
    let pool = rt
        .block_on(sqlx::Pool::connect_with(conn_opts))
        .expect("connect to postgres");
    let db = Database::new(pool);

    // HTTPS server
    let tls_resolver = Box::new(TlsResolver::new(
        db.clone(),
        args.wildcard_fqdn,
        Arc::new(ChainAndPrivateKey::new(
            args.cert.wildcard_cert_full_chain,
            args.cert.wildcard_cert_private_key,
        )),
        Duration::from_secs(args.certificates_ttl_seconds),
    ));

    let host_resolver = CachingHostResolver::new(
        CloudmapHostResolver::new(ServiceDiscoveryClient::new(&aws_config), db),
        Duration::from_secs(args.resolver_ttl_seconds),
    );

    let mut proxy = pingora::prelude::http_proxy_service(
        &server.configuration,
        EcsProxy::new(host_resolver, args.max_rps, args.upstream_config),
    );

    let proxy_address = format!("0.0.0.0:{}", args.proxy_port);

    info!("Running proxy with TLS on address {proxy_address}");

    let mut tls_settings = TlsSettings::with_callbacks(tls_resolver).unwrap();

    tls_settings.enable_h2();

    info!(
        tcp_fast_open_queue_size = args.downstream_config.tcp_fast_open_queue_size,
        tcp_keepalive_idle_secs = args.downstream_config.downstream_tcp_keepalive_idle_secs,
        tcp_keepalive_interval_secs = args
            .downstream_config
            .downstream_tcp_keepalive_interval_secs,
        tcp_keepalive_probe_count = args.downstream_config.downstream_tcp_keepalive_probe_count,
        "Downstream TCP socket options configured"
    );

    let mut downstream_tcp_socket_options = pingora::listeners::TcpSocketOptions::default();
    downstream_tcp_socket_options.tcp_fastopen =
        Some(args.downstream_config.tcp_fast_open_queue_size as usize);

    // A value slightly lower than TCP_KEEPIDLE + TCP_KEEPINTVL * TCP_KEEPCNT,
    // see article below for context:
    // https://blog.cloudflare.com/when-tcp-sockets-refuse-to-die/#note-about-using-application-timeouts
    // Calculate total TCP user timeout: idle period + (interval * count)
    let user_timeout_secs = args.downstream_config.downstream_tcp_keepalive_idle_secs
        + (args
            .downstream_config
            .downstream_tcp_keepalive_interval_secs
            * args.downstream_config.downstream_tcp_keepalive_probe_count as u64)
        - 5;

    downstream_tcp_socket_options.tcp_keepalive = Some(TcpKeepalive {
        idle: Duration::from_secs(args.downstream_config.downstream_tcp_keepalive_idle_secs),
        interval: Duration::from_secs(
            args.downstream_config
                .downstream_tcp_keepalive_interval_secs,
        ),
        count: args.downstream_config.downstream_tcp_keepalive_probe_count,
        #[cfg(target_os = "linux")]
        user_timeout: Duration::from_secs(user_timeout_secs),
    });

    proxy.add_tls_with_settings(
        &proxy_address,
        Some(downstream_tcp_socket_options),
        tls_settings,
    );

    let mut healthz_service = Service::new("Healthz Service".to_string(), TcpHealthzService);
    let healthz_address = format!("0.0.0.0:{}", args.tcp_healthcheck_port);

    healthz_service.add_tcp(&healthz_address);

    tracing::info!("Running tcp healthz service on address {healthz_address}");

    server.add_services(vec![Box::new(healthz_service), Box::new(proxy)]);

    server.run_forever();
}
