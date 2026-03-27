use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use moka::future::Cache;

use crate::resolver::{EcsHostResolution, EcsHostResolver, ResolutionError};

/// A caching wrapper around any `EcsHostResolver` implementation.
///
/// This resolver caches successful resolution results (both resolved and unresolvable hosts)
/// to prevent repeated expensive calls to the underlying resolver (e.g., ServiceDiscovery API).
/// Infrastructure errors (database/cloudmap failures) are not cached to allow for recovery
/// on subsequent attempts.
/// Uses `moka::future::Cache` with TTL-based expiration and LRU eviction.
///
/// ## Features
/// - Per-key stampede prevention using `try_get_with`
/// - Configurable TTL and maximum capacity
/// - Preserves original error information through cloning (no synthetic errors)
pub struct CachingHostResolver<T> {
    resolver: Arc<T>,
    /// Async cache for host resolutions (resolved or unresolvable).
    /// Key: host name as String or the fully qualified domain name (FQDN).
    /// Errors are not cached.
    cache: Cache<String, Arc<EcsHostResolution>>,
}

impl<T> CachingHostResolver<T> {
    /// Creates a new caching host resolver with the specified TTL.
    ///
    /// # Arguments
    /// * `resolver` - The underlying resolver to wrap
    /// * `ttl` - Time-to-live for cached entries
    ///
    /// # Example
    /// ```ignore
    /// let resolver = CachingHostResolver::new(underlying_resolver, Duration::from_secs(300));
    /// ```
    pub fn new(resolver: T, ttl: Duration) -> Self {
        Self::with_capacity(resolver, ttl, 10_000)
    }

    /// Creates a new caching host resolver with custom TTL and capacity.
    ///
    /// # Arguments
    /// * `resolver` - The underlying resolver to wrap
    /// * `ttl` - Time-to-live for cached entries
    /// * `max_capacity` - Maximum number of entries to cache
    pub fn with_capacity(resolver: T, ttl: Duration, max_capacity: u64) -> Self {
        let cache = Cache::builder()
            .time_to_live(ttl)
            .max_capacity(max_capacity)
            .build();

        Self {
            resolver: Arc::new(resolver),
            cache,
        }
    }
}

#[async_trait]
impl<T: EcsHostResolver + Send + Sync> EcsHostResolver for CachingHostResolver<T> {
    async fn resolve_host(&self, host: &str) -> Result<Arc<EcsHostResolution>, ResolutionError> {
        tracing::trace!(%host, "Checking cache for an existing host resolution");

        let host_key = host.to_string();
        let resolver = Arc::clone(&self.resolver);

        // Use try_get_with for per-key stampede prevention to avoid expensive db + cloudmap calls
        match self
            .cache
            .try_get_with(host_key, async move {
                tracing::debug!(%host, "Cache miss - resolving host");
                let result = resolver.resolve_host(host).await?;
                Ok::<Arc<EcsHostResolution>, ResolutionError>(result.into())
            })
            .await
        {
            Ok(resolved) => {
                tracing::trace!(
                    %host,
                    resolution = ?resolved,
                    "Host resolution complete"
                );
                Ok(resolved)
            }
            Err(err) => {
                tracing::error!(
                    %host,
                    error = &*err as &dyn std::error::Error,
                    "Host resolution failed"
                );
                Err(err.into())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use rstest::{fixture, rstest};
    use std::{net::SocketAddr, sync::Arc, time::Duration};
    use tokio::{sync::Mutex, task::JoinSet};

    use super::*;
    use crate::resolver::{EcsHostResolution, EcsHostResolver, ResolutionError};

    #[derive(Debug)]
    struct MockResolver {
        responses: Mutex<Vec<Result<EcsHostResolution, ResolutionError>>>,
        call_count: Mutex<usize>,
    }

    impl MockResolver {
        fn new(responses: Vec<Result<EcsHostResolution, ResolutionError>>) -> Self {
            Self {
                responses: Mutex::new(responses),
                call_count: Mutex::new(0),
            }
        }

        async fn get_call_count(&self) -> usize {
            *self.call_count.lock().await
        }
    }

    #[async_trait]
    impl EcsHostResolver for MockResolver {
        async fn resolve_host(&self, _host: &str) -> Result<EcsHostResolution, ResolutionError> {
            // Add some delay so the first call isn't immediately cached.
            tokio::time::sleep(Duration::from_millis(50)).await;
            *self.call_count.lock().await += 1;
            self.responses
                .lock()
                .await
                .pop()
                .unwrap_or(Err(ResolutionError::Database(sqlx::Error::RowNotFound)))
        }
    }

    #[fixture]
    fn resolved_host() -> EcsHostResolution {
        EcsHostResolution::Resolved {
            project_id: "test-project".to_string(),
            address: Some("127.0.0.1:8080".parse::<SocketAddr>().unwrap()),
        }
    }

    #[fixture]
    fn unresolvable_host() -> EcsHostResolution {
        EcsHostResolution::Unresolvable
    }

    #[rstest]
    #[tokio::test]
    async fn test_cache_hit_returns_cached_result(resolved_host: EcsHostResolution) {
        let mock_resolver = MockResolver::new(vec![Ok(resolved_host.clone())]);
        let caching_resolver = CachingHostResolver::new(mock_resolver, Duration::from_secs(300));

        // First call should hit the underlying resolver
        let result1 = caching_resolver.resolve_host("test.com").await.unwrap();
        assert_eq!(*result1, resolved_host);
        assert_eq!(caching_resolver.resolver.get_call_count().await, 1);

        // Second call should hit the cache
        let result2 = caching_resolver.resolve_host("test.com").await.unwrap();
        assert_eq!(*result2, resolved_host);
        assert_eq!(caching_resolver.resolver.get_call_count().await, 1); // No additional calls

        // Results should be the same Arc
        assert!(Arc::ptr_eq(&result1, &result2));
    }

    #[rstest]
    #[tokio::test]
    async fn test_cache_miss_calls_underlying_resolver(resolved_host: EcsHostResolution) {
        let mock_resolver =
            MockResolver::new(vec![Ok(resolved_host.clone()), Ok(resolved_host.clone())]);
        let caching_resolver = CachingHostResolver::new(mock_resolver, Duration::from_secs(300));

        // Different hosts should both call the underlying resolver
        let _result1 = caching_resolver.resolve_host("test1.com").await.unwrap();
        let _result2 = caching_resolver.resolve_host("test2.com").await.unwrap();

        assert_eq!(caching_resolver.resolver.get_call_count().await, 2);
    }

    #[rstest]
    #[tokio::test]
    async fn test_infrastructure_errors_are_not_cached(_unresolvable_host: EcsHostResolution) {
        let db_error1 = ResolutionError::Database(sqlx::Error::RowNotFound);
        let db_error2 = ResolutionError::Database(sqlx::Error::RowNotFound);
        let mock_resolver = MockResolver::new(vec![Err(db_error2), Err(db_error1)]);
        let caching_resolver = CachingHostResolver::new(mock_resolver, Duration::from_secs(300));

        // First call should fail
        let result1 = caching_resolver.resolve_host("nonexistent.com").await;
        assert!(result1.is_err());
        assert_eq!(caching_resolver.resolver.get_call_count().await, 1);

        // Second call should also fail and hit the resolver again (infrastructure errors are not cached)
        let result2 = caching_resolver.resolve_host("nonexistent.com").await;
        assert!(result2.is_err());
        assert_eq!(caching_resolver.resolver.get_call_count().await, 2); // Called again
    }

    #[rstest]
    #[tokio::test]
    async fn test_concurrent_requests_stampede_prevention(resolved_host: EcsHostResolution) {
        let mock_resolver = MockResolver::new(vec![
            Ok(resolved_host.clone()),
            Ok(resolved_host.clone()),
            Ok(resolved_host.clone()),
            Ok(resolved_host.clone()),
            Ok(resolved_host.clone()),
            Ok(resolved_host.clone()),
            Ok(resolved_host.clone()),
            Ok(resolved_host.clone()),
            Ok(resolved_host.clone()),
            Ok(resolved_host.clone()),
        ]);
        let caching_resolver = Arc::new(CachingHostResolver::new(
            mock_resolver,
            Duration::from_secs(300),
        ));

        // Launch multiple concurrent requests for the same host
        let mut set = JoinSet::new();
        for _ in 0..10 {
            let resolver = Arc::clone(&caching_resolver);
            set.spawn(async move { resolver.resolve_host("concurrent.com").await });
        }

        // Wait for all requests to complete
        let results = set.join_all().await;
        // All requests should succeed
        for result in &results {
            assert!(result.is_ok());
        }

        // Only one call should have been made to the underlying resolver
        assert_eq!(caching_resolver.resolver.get_call_count().await, 1);

        // All results should be the same Arc (same pointer)
        let results: Vec<Arc<EcsHostResolution>> =
            results.into_iter().flat_map(Result::ok).collect();

        let first = &results[0];
        assert!(results.iter().all(|r| Arc::ptr_eq(first, r)));
    }

    #[rstest]
    #[tokio::test]
    async fn test_unresolvable_host_caching(unresolvable_host: EcsHostResolution) {
        let mock_resolver = MockResolver::new(vec![Ok(unresolvable_host.clone())]);
        let caching_resolver = CachingHostResolver::new(mock_resolver, Duration::from_secs(300));

        // First call should cache the unresolvable result
        let result1 = caching_resolver
            .resolve_host("unresolvable.com")
            .await
            .unwrap();
        assert_eq!(*result1, EcsHostResolution::Unresolvable);
        assert_eq!(caching_resolver.resolver.get_call_count().await, 1);

        // Second call should return cached result
        let result2 = caching_resolver
            .resolve_host("unresolvable.com")
            .await
            .unwrap();
        assert_eq!(*result2, EcsHostResolution::Unresolvable);
        assert_eq!(caching_resolver.resolver.get_call_count().await, 1);
    }

    #[rstest]
    #[tokio::test]
    async fn test_cloudmap_error_handling() {
        use aws_sdk_servicediscovery::types::error::InstanceNotFound;

        let cloudmap_error1 = ResolutionError::Cloudmap(
            aws_sdk_servicediscovery::Error::InstanceNotFound(InstanceNotFound::builder().build()),
        );

        let cloudmap_error2 = ResolutionError::Cloudmap(
            aws_sdk_servicediscovery::Error::InstanceNotFound(InstanceNotFound::builder().build()),
        );

        // Provide two errors since infrastructure errors are not cached (in reverse order due to pop)
        let mock_resolver = MockResolver::new(vec![Err(cloudmap_error2), Err(cloudmap_error1)]);
        let caching_resolver = CachingHostResolver::new(mock_resolver, Duration::from_secs(300));

        // First call should fail
        let result1 = caching_resolver.resolve_host("cloudmap-error.com").await;
        assert!(result1.is_err());

        match result1.unwrap_err() {
            // TODO: The error is wrapped in ResolutionError::Cache, which contains the original error (e.g., Cloudmap)
            // This check ensures that the inner error is a Cloudmap error, and prints it for debugging if not.
            ResolutionError::Cache(inner) => {
                dbg!(&inner);
                match &*inner {
                    ResolutionError::Cloudmap(_) => {}
                    other => {
                        dbg!(other);
                        panic!("Expected inner cloudmap error");
                    }
                }
            }
            other => {
                dbg!(&other);
                panic!("Expected cache error wrapping cloudmap error");
            }
        }

        assert_eq!(caching_resolver.resolver.get_call_count().await, 1);

        // Second call should also fail and hit the resolver again (infrastructure errors are not cached)
        let result2 = caching_resolver.resolve_host("cloudmap-error.com").await;
        assert!(result2.is_err());
        assert_eq!(caching_resolver.resolver.get_call_count().await, 2);
    }
}
