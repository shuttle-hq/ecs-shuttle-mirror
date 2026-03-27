pub mod headers;
pub mod key;
pub mod metrics;
pub mod models;
pub mod otlp_tracing_bridge;
pub mod query;
pub mod tracing;

pub enum Backend {
    Control,
    Proxy,
}

impl Backend {
    pub fn as_str(&self) -> &'static str {
        match self {
            Backend::Control => "control",
            Backend::Proxy => "proxy",
        }
    }
}
