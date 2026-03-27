use clap::Parser;
use fqdn::FQDN;

#[derive(Parser, Debug)]
pub struct Args {
    /// Port to listen to, in HTTPS or HTTP
    #[arg(long, env, default_value_t = 8000)]
    pub proxy_port: u16,

    /// Port to serve TCP healthchecks on.
    #[arg(long, env, default_value_t = 8001)]
    pub tcp_healthcheck_port: u16,

    /// Port to serve prometheus metrics on
    #[arg(long, env, default_value_t = 9090)]
    pub metrics_port: u16,

    /// TTL in seconds for the cache for the project resolver.
    #[arg(long, env, default_value_t = 30)]
    pub resolver_ttl_seconds: u64,

    /// FQDN without the *. at the beginning that should be considered a wildcard. Every host
    /// that ends with that subdomain will be served a single SSL certificate matching this
    /// wildcard domain.
    #[arg(long, env)]
    pub wildcard_fqdn: FQDN,

    /// TTL for the certificate in memory
    #[arg(long, env, default_value_t = 60)]
    pub certificates_ttl_seconds: u64,

    #[command(flatten)]
    pub cert: WildcardCertArgs,

    #[command(flatten)]
    pub db: DbConfig,

    /// Max requests per second for the rate limiter. Note that since this happens at the
    /// application level, the limit we set here is multiplied by number of proxy instances.
    #[arg(long, env, default_value_t = 50)]
    pub max_rps: isize,

    /// Pingora configuration file.
    #[arg(long, env, default_value = "conf.yaml")]
    pub pingora_conf: String,

    #[command(flatten)]
    pub upstream_config: UpstreamConfig,

    #[command(flatten)]
    pub downstream_config: DownstreamConfig,
}

#[derive(Parser, Clone, Debug)]
pub struct UpstreamConfig {
    /// If the connection can be reused, how long the connection should wait to be reused before it
    /// shuts down.
    #[arg(long, env, default_value_t = 60)]
    pub idle_timeout_secs: u64,

    /// The time a connection needs to be idle before TCP begins sending out keep-alive probes.
    #[arg(long, env, default_value_t = 45)]
    pub upstream_tcp_keepalive_idle_secs: u64,

    /// TCP Keep-alive interval in seconds between keep-alive probes.
    #[arg(long, env, default_value_t = 45)]
    pub upstream_tcp_keepalive_interval_secs: u64,

    /// TCP Keep-alive number of failed probes before dropping the connection.
    #[arg(long, env, default_value_t = 9)]
    pub upstream_tcp_keepalive_probe_count: usize,

    /// Number of concurrent H2 streams to handle in a single connection.
    /// This currently does nothing, as upstream always uses HTTP/1
    #[arg(long, env, default_value_t = 100)]
    pub max_h2_streams: usize,

    /// How long a TCP connection should try to establish a connection before timing out.
    #[arg(long, env, default_value_t = 60)]
    pub tcp_connection_timeout_secs: u64,

    /// The timeout for reading headers and body from an upstream response.
    #[arg(long, env, default_value_t = 100)]
    pub read_timeout_secs: u64,

    /// The timeout for transmitting a request upstream.
    #[arg(long, env, default_value_t = 60)]
    pub write_timeout_secs: u64,

    /// Whether or not to enable tcp fast open.
    /// https://developers.cloudflare.com/fundamentals/reference/tcp-connections/#tcp-fast-open-tfo
    #[arg(long, env, default_value_t = true)]
    pub tcp_fast_open: bool,
}

#[derive(Parser, Clone, Debug)]
pub struct DownstreamConfig {
    /// TCP Fast Open queue size for downstream connections (client-facing)
    #[arg(long, env, default_value_t = 20)]
    pub tcp_fast_open_queue_size: u32,

    /// The time a downstream connection needs to be idle before TCP begins sending out keep-alive probes.
    #[arg(long, env, default_value_t = 120)]
    pub downstream_tcp_keepalive_idle_secs: u64,

    /// TCP Keep-alive interval in seconds between keep-alive probes for downstream connections.
    #[arg(long, env, default_value_t = 45)]
    pub downstream_tcp_keepalive_interval_secs: u64,

    /// TCP Keep-alive number of failed probes before dropping the downstream connection.
    #[arg(long, env, default_value_t = 9)]
    pub downstream_tcp_keepalive_probe_count: usize,
}

#[derive(Clone, Parser)]
pub struct WildcardCertArgs {
    #[arg(long, env)]
    #[cfg_attr(feature = "local", arg(value_parser = Self::read_from_path))]
    pub wildcard_cert_full_chain: String,
    #[arg(long, env)]
    #[cfg_attr(feature = "local", arg(value_parser = Self::read_from_path))]
    pub wildcard_cert_private_key: String,
}

#[cfg(feature = "local")]
impl WildcardCertArgs {
    fn read_from_path(cert: &str) -> Result<String, clap::Error> {
        // note: a more elaborate check like `Path::exists() && Path::is_file()`
        // is unnecessary here as `Path::is_file` will only return `true` if the
        // path in question points to an on-disk file (not directory), *and* a
        // file actually exists there
        if std::path::Path::is_file(cert.as_ref()) {
            std::fs::read_to_string(cert).map_err(clap::Error::from)
        } else {
            Ok(cert.into())
        }
    }
}

impl std::fmt::Debug for WildcardCertArgs {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("[REDACTED]")
    }
}

#[derive(Parser, Clone)]
pub struct DbConfig {
    #[arg(env = "POSTGRES_HOST")]
    pub host: String,
    #[arg(env = "POSTGRES_PORT")]
    pub port: u16,
    #[arg(env = "POSTGRES_USER")]
    pub user: String,
    #[arg(env = "POSTGRES_PASSWORD")]
    pub password: String,
    #[arg(env = "POSTGRES_DB")]
    pub name: String,
}

// We manually implement Debug to avoid logging sensitive values.
impl std::fmt::Debug for DbConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DbConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("user", &self.user)
            .field("password", &"[REDACTED]")
            .field("name", &self.name)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::DbConfig;

    /// Validate that the custom `Debug` impl for [`DbConfig`](DbConfig)
    /// does not leak potentially sensitive / secret data
    #[test]
    fn db_config_does_not_leak_secrets() {
        let password = "secure_secret".to_string();
        let db_config = DbConfig {
            password: password.clone(),
            host: "host".to_string(),
            port: 9001,
            user: "user".to_string(),
            name: "name".to_string(),
        };
        let out = format!("{db_config:?}");
        // verify password is not present and REDACTED is
        assert!(
            !out.contains(password.as_str()),
            "expected DbConfig to redact password, but got: {out}"
        );
        assert!(out.contains("REDACTED"));
    }
}
