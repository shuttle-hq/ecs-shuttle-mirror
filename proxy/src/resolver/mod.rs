pub mod caching;
pub mod cloudmap;

use std::{net::SocketAddr, sync::Arc};

pub use async_trait::async_trait;
use shuttle_backends_internal::models::state::{CustomCertificate, DomainRoute};

#[derive(Debug, thiserror::Error)]
pub enum ResolutionError {
    #[error(transparent)]
    Database(#[from] sqlx::Error),
    #[error(transparent)]
    Cloudmap(#[from] aws_sdk_servicediscovery::Error),
    #[error(transparent)]
    Cache(#[from] Arc<ResolutionError>),
}

#[derive(Clone, Debug)]
#[cfg_attr(any(test, feature = "integration-tests"), derive(Eq, PartialEq))]
pub enum EcsHostResolution {
    Unresolvable,
    Resolved {
        project_id: String,
        address: Option<SocketAddr>,
    },
}

impl AsRef<EcsHostResolution> for EcsHostResolution {
    #[inline(always)]
    fn as_ref(&self) -> &EcsHostResolution {
        self
    }
}

#[async_trait]
pub trait EcsHostResolver: Sync {
    async fn resolve_host(
        &self,
        host: &str,
    ) -> Result<
        impl std::fmt::Debug + AsRef<EcsHostResolution> + Into<Arc<EcsHostResolution>>,
        ResolutionError,
    >;
}

#[async_trait]
pub trait RouteResolver: Send + Sync {
    async fn get_domain_route(
        &self,
        hostname: &str,
    ) -> Result<Option<DomainRoute>, ResolutionError>;
}

#[async_trait]
pub trait CertificateResolver: Send + Sync {
    async fn get_domain_cert(
        &self,
        hostname: &str,
    ) -> Result<Option<CustomCertificate>, ResolutionError>;
}
