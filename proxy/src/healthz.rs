use std::sync::Arc;

use async_trait::async_trait;
use pingora::{apps::ServerApp, protocols::Stream, server::ShutdownWatch};

#[derive(Clone)]
pub struct TcpHealthzService;

#[async_trait]
impl ServerApp for TcpHealthzService {
    /// For the NLB TCP healthchecks, we just need a TCP connection to be successfully established,
    /// so we do nothing with the session.
    async fn process_new(
        self: &Arc<Self>,
        mut _session: Stream,
        _shutdown: &ShutdownWatch,
    ) -> Option<Stream> {
        None
    }
}
