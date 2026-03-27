use shuttle_backends_internal::{
    models::state::{CustomCertificate, DomainRoute},
    query::{PROXY_GET_DOMAIN_CERT_SQL, PROXY_GET_DOMAIN_ROUTE_SQL},
};
pub use sqlx::postgres::PgPool as DbConnectionPool;
use tracing::instrument;

use crate::resolver::{async_trait, CertificateResolver, ResolutionError, RouteResolver};

/// The cluster id of the control aurora cluster, we add this to the instrumentation of all our
/// control database queries, so we can easily group them in Datadog.
const AURORA_CLUSTER_ID: &str = "control-rds";

#[derive(Clone)]
pub struct Database {
    pool: DbConnectionPool,
}

impl From<DbConnectionPool> for Database {
    fn from(pool: DbConnectionPool) -> Self {
        Self { pool }
    }
}

impl Database {
    pub fn new(pool: DbConnectionPool) -> Self {
        pool.into()
    }

    #[inline]
    #[allow(dead_code)]
    #[cfg(any(test, feature = "integration-tests"))]
    pub fn pool(&self) -> &DbConnectionPool {
        &self.pool
    }
}

#[async_trait]
impl RouteResolver for Database {
    #[instrument(skip_all, fields(
        shuttle.domain.fqdn = fqdn,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    async fn get_domain_route(&self, fqdn: &str) -> Result<Option<DomainRoute>, ResolutionError> {
        sqlx::query_as(PROXY_GET_DOMAIN_ROUTE_SQL)
            .bind(fqdn)
            .fetch_optional(&self.pool)
            .await
            .map_err(Into::into)
    }
}

#[async_trait]
impl CertificateResolver for Database {
    #[instrument(skip_all, fields(
        shuttle.domain.fqdn = hostname,
        shuttle.aurora.cluster.id = AURORA_CLUSTER_ID,
    ))]
    async fn get_domain_cert(
        &self,
        hostname: &str,
    ) -> Result<Option<CustomCertificate>, ResolutionError> {
        sqlx::query_as(PROXY_GET_DOMAIN_CERT_SQL)
            .bind(hostname)
            .fetch_optional(&self.pool)
            .await
            .map_err(Into::into)
    }
}
