use std::{net::SocketAddr, sync::LazyLock, time::Duration};

use async_trait::async_trait;
use fqdn::FQDN;
use pingora::{
    http::{RequestHeader, ResponseHeader},
    prelude::{ProxyHttp, Result as PingoraResult},
    protocols::{http::error_resp::HTTP_400_RESPONSE, TcpKeepalive},
    proxy::Session,
    upstreams::peer::HttpPeer,
    Error,
    ErrorType::HTTPStatus,
};
use pingora_limits::rate::Rate;
use prometheus::HistogramTimer;
use tracing::Instrument;

use crate::{
    args::UpstreamConfig,
    monitoring,
    resolver::{EcsHostResolution, EcsHostResolver},
};

static RATE_LIMITER: LazyLock<Rate> = LazyLock::new(|| Rate::new(Duration::from_secs(1)));

pub struct EcsProxy<T> {
    resolver: T,
    /// Max requests per second for the rate limiter. Note that since this happens at the application
    /// level, the limit we set here is multiplied by number of proxy instances.
    max_rps: isize,
    upstream_config: UpstreamConfig,
}

impl<T: EcsHostResolver> EcsProxy<T> {
    pub fn new(resolver: T, max_rps: isize, upstream_config: UpstreamConfig) -> EcsProxy<T> {
        EcsProxy {
            resolver,
            max_rps,
            upstream_config,
        }
    }
}

#[derive(Debug)]
pub enum EcsProxyCtx {
    NotFound,
    FilteredOut {
        pingora_latency: Option<HistogramTimer>,
    },
    ResolvedProject {
        address: SocketAddr,
        pingora_latency: Option<HistogramTimer>,
        project_latency: Option<HistogramTimer>,
        peer_ip: String,
    },
}

#[async_trait]
impl<T: EcsHostResolver> ProxyHttp for EcsProxy<T> {
    type CTX = EcsProxyCtx;

    fn new_ctx(&self) -> Self::CTX {
        EcsProxyCtx::NotFound
    }

    async fn upstream_peer(
        &self,
        _session: &mut Session,
        ctx: &mut Self::CTX,
    ) -> PingoraResult<Box<HttpPeer>> {
        match *ctx {
            EcsProxyCtx::NotFound | EcsProxyCtx::FilteredOut { .. } => {
                Err(Error::new(pingora::Custom(
                    "not found, but we should have already answered with something at this stage",
                )))
            }
            EcsProxyCtx::ResolvedProject { address, .. } => {
                let mut http_peer = HttpPeer::new(address, false, "".to_string());

                // If the connection can be reused, how long the connection
                // should wait to be reused before it shuts down.
                http_peer.options.idle_timeout =
                    Some(Duration::from_secs(self.upstream_config.idle_timeout_secs));
                // The TCP keepalive setting that should be applied to this connection
                http_peer.options.tcp_keepalive = Some(TcpKeepalive {
                    // CF uses 900 seconds and 30 second intervals upstream?
                    // https://developers.cloudflare.com/fundamentals/reference/connection-limits/#between-cloudflare-and-origin-server
                    // They use 400 seconds and 75 second intervals 9 times downstream:
                    // https://developers.cloudflare.com/fundamentals/reference/tcp-connections/#tcp-connections-and-keep-alives
                    idle: Duration::from_secs(self.upstream_config.upstream_tcp_keepalive_idle_secs),
                    // Caddy default is 15s. CF uses 30s?
                    interval: Duration::from_secs(self.upstream_config.upstream_tcp_keepalive_interval_secs),
                    count: self.upstream_config.upstream_tcp_keepalive_probe_count,
                    #[cfg(target_os = "linux")]
                    // A value slightly lower than TCP_KEEPIDLE + TCP_KEEPINTVL * TCP_KEEPCNT,
                    // see article below for context:
                    // https://blog.cloudflare.com/when-tcp-sockets-refuse-to-die/#note-about-using-application-timeouts
                    user_timeout: Duration::from_secs(
                        ((self.upstream_config.upstream_tcp_keepalive_idle_secs + self.upstream_config.upstream_tcp_keepalive_interval_secs)
                        * self.upstream_config.upstream_tcp_keepalive_probe_count as u64) - 5
                    ),
                });
                // How many concurrent h2 stream are allowed in the same connection
                http_peer.options.max_h2_streams = self.upstream_config.max_h2_streams;
                http_peer.options.verify_cert = false;
                http_peer.options.verify_hostname = false;
                http_peer.options.set_http_version(1, 1);
                http_peer.group_key = 0;

                // How long a TCP connection should try to establish a connection before timing out.
                // Default in nginx is 60s:
                // https://nginx.org/en/docs/http/ngx_http_proxy_module.html#proxy_connect_timeout
                // Envoy uses 5 seconds as default:
                // https://www.envoyproxy.io/docs/envoy/latest/faq/configuration/timeouts#tcp
                // CF uses 30s for tunnels: https://developers.cloudflare.com/cloudflare-one/connections/connect-networks/configure-tunnels/cloudflared-parameters/origin-parameters/#connecttimeout
                http_peer.options.connection_timeout = Some(Duration::from_secs(
                    self.upstream_config.tcp_connection_timeout_secs,
                ));
                // The timeout for reading headers and body from a response, the default in nginx is
                // 60s: https://nginx.org/en/docs/http/ngx_http_proxy_module.html#proxy_read_timeout
                // CF uses 100s, but allows you to configure it.
                http_peer.options.read_timeout =
                    Some(Duration::from_secs(self.upstream_config.read_timeout_secs));
                // The timeout transmitting a request to upstream, the default in nginx is
                // 60s: https://nginx.org/en/docs/http/ngx_http_proxy_module.html#proxy_read_timeout
                // CF uses 30s.
                http_peer.options.write_timeout =
                    Some(Duration::from_secs(self.upstream_config.write_timeout_secs));

                http_peer.options.tcp_fast_open = self.upstream_config.tcp_fast_open;

                let peer = Box::new(http_peer);

                Ok(peer)
            }
        }
    }

    async fn upstream_request_filter(
        &self,
        _session: &mut Session,
        upstream_request: &mut RequestHeader,
        ctx: &mut Self::CTX,
    ) -> PingoraResult<()> {
        match ctx {
            EcsProxyCtx::ResolvedProject {
                peer_ip,
                pingora_latency,
                ..
            } => {
                let res = upstream_request.insert_header("X-Forwarded-For", peer_ip.to_string());

                // Drop the pingora latency histogram at the end of this scope,
                // filtered requests will drop in response_filter
                if pingora_latency.is_some() {
                    *pingora_latency = None;
                }
                res
            }
            _ => {
                return Err(Error::new(pingora::Custom(
                    "project should be resolved in this phase of the proxy request",
                )));
            }
        }
    }

    async fn request_filter(
        &self,
        session: &mut Session,
        ctx: &mut Self::CTX,
    ) -> PingoraResult<bool> {
        let pingora_latency = Some(monitoring::PROXY_LATENCY.start_timer());

        monitoring::TOTAL_REQUESTS.inc();

        tracing::trace!("Received request");

        // Extract the peer address for our rate limiter.
        let Some(peer_address) = session.client_addr() else {
            // The peer address is missing, close the connection
            // and drop it from the connection pool
            return session.respond_error(500).await.map(|_| true);
        };

        let peer_ip = match peer_address {
            pingora::protocols::l4::socket::SocketAddr::Inet(addr) => addr.ip(),
            pingora::protocols::l4::socket::SocketAddr::Unix(_) => {
                // This should not be possible.
                tracing::error!("received request on unix socket connection");
                // The peer address is invalid, close the connection
                // and drop it from the connection pool
                return session.respond_error(500).await.map(|_| true);
            }
        }
        .to_string();

        tracing::trace!("peer ip: {}", &peer_ip);

        // Extract the content-length header if it exists, and record it for our metrics.
        if let Some(content_length) = session
            .get_header(http::header::CONTENT_LENGTH)
            .and_then(|len| len.to_str().ok())
            .and_then(|len| len.parse::<f64>().ok())
        {
            monitoring::REQUEST_CONTENT_LENGTH.observe(content_length);
        };

        let curr_window_requests = RATE_LIMITER.observe(&peer_ip, 1);

        if curr_window_requests > self.max_rps {
            // rate limited, return 429

            let mut header = ResponseHeader::build(429, None)?;
            header.insert_header("X-Rate-Limit-Limit", self.max_rps.to_string())?;
            header.insert_header("X-Rate-Limit-Remaining", "0")?;
            header.insert_header("X-Rate-Limit-Reset", "1")?;
            session.set_keepalive(None);
            session
                .write_response_header(Box::new(header), true)
                .await?;
            return Ok(true);
        }

        // Extract the request host, from the header if HTTP/1.1, or from the uri if HTTP/2.
        let Some(host) = session
            .get_header(http::header::HOST)
            .and_then(|host| host.to_str().ok())
            .or_else(|| session.req_header().uri.host())
        else {
            *ctx = Self::CTX::FilteredOut { pingora_latency };
            // Missing host header should return HTTP 400
            return session
                .write_response_header(Box::new(HTTP_400_RESPONSE.clone()), true)
                .await
                .map(|_| true);
        };

        tracing::trace!(?host, "Got host header");

        // TODO: shouldn't we rather check the uri?
        let Ok(_fqdn) = host.parse::<FQDN>() else {
            *ctx = Self::CTX::FilteredOut { pingora_latency };
            // This is the health check branch, just return HTTP 200
            return session
                .write_response_header(Box::new(ResponseHeader::build(200, None)?), true)
                .await
                .map(|_| true);
        };

        // start the span here to avoid instrumenting health checks
        let span = tracing::debug_span!("resolve_host", %host);
        let resolved_host = self
            .resolver
            .resolve_host(host)
            .instrument(span)
            .await
            .map(Into::into)
            .map_err(|error| {
                tracing::error!(
                    error = &error as &dyn std::error::Error,
                    %host,
                    "couldn't resolve host"
                );
                Error::new_in(pingora::ErrorType::CustomCode(
                    "error while resolving host",
                    500,
                ))
            })?;

        let (address, project_id) = match resolved_host.as_ref() {
            EcsHostResolution::Resolved {
                project_id,
                address: Some(address),
            } => (address, project_id),
            EcsHostResolution::Unresolvable | EcsHostResolution::Resolved { address: None, .. } => {
                *ctx = Self::CTX::FilteredOut { pingora_latency };
                return session
                    .write_response_header(Box::new(ResponseHeader::build(404, None)?), true)
                    .await
                    .map(|_| true);
            }
        };

        let timer = monitoring::REQUEST_DURATION
            .with_label_values(&[])
            .start_timer();

        tracing::trace!(%address, %host, "Resolved peer");

        match monitoring::TOTAL_REQUESTS_BY_PROJECT.get_metric_with_label_values(&[project_id]) {
            Ok(counter) => counter.inc(),
            Err(error) => tracing::error!(
                error = &error as &dyn std::error::Error,
                "failed to increment `total_requests_by_project` counter"
            ),
        };

        *ctx = EcsProxyCtx::ResolvedProject {
            address: *address,
            pingora_latency,
            project_latency: Some(timer),
            peer_ip,
        };

        Ok(false)
    }

    fn upstream_response_filter(
        &self,
        _session: &mut Session,
        _upstream_response: &mut ResponseHeader,
        ctx: &mut Self::CTX,
    ) -> PingoraResult<()> {
        // Explicitly de-allocate histograms so they are dropped here.
        // This will trigger the histogram timer stop.
        match ctx {
            EcsProxyCtx::FilteredOut { pingora_latency } => {
                *pingora_latency = None;
            }
            EcsProxyCtx::ResolvedProject {
                pingora_latency,
                project_latency,
                ..
            } => {
                *pingora_latency = None;
                *project_latency = None;
            }
            _ => (),
        }

        Ok(())
    }

    async fn logging(&self, _session: &mut Session, error: Option<&Error>, ctx: &mut Self::CTX) {
        if let Some(err) = error {
            match (ctx, &err.etype) {
                (EcsProxyCtx::ResolvedProject { .. }, HTTPStatus(code)) => {
                    monitoring::ERRORED_REQUESTS
                        .with_label_values(&[&code.to_string(), err.esource().as_str()])
                        .inc()
                }

                (EcsProxyCtx::ResolvedProject { .. }, other) => monitoring::ERRORED_REQUESTS
                    .with_label_values(&[err.esource().as_str(), &format!("{other:?}")])
                    .inc(),
                (_, other) => monitoring::ERRORED_REQUESTS
                    .with_label_values(&[err.esource().as_str(), &format!("{other:?}")])
                    .inc(),
            }
            tracing::error!(
                error.message = %err,
                "error.type" = err.etype.as_str(),
                error.source = err.esource.as_str(),
                "proxy request errored"
            );
        }
    }

    fn fail_to_connect(
        &self,
        _session: &mut Session,
        _peer: &HttpPeer,
        _ctx: &mut Self::CTX,
        error: Box<Error>,
    ) -> Box<Error> {
        monitoring::FAILED_CONNECTIONS.inc();
        error
    }
}
