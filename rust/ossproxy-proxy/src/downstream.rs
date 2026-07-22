use std::sync::Arc;

use async_trait::async_trait;
use pingora::{
    apps::{HttpServerApp, HttpServerOptions, ReusedHttpStream},
    protocols::http::ServerSession,
    server::ShutdownWatch,
};

use crate::admission::AdmissionController;

/// Caps connections before Pingora allocates and parses request headers.
pub(crate) struct GuardedHttpApp<A> {
    inner: Arc<A>,
    admission: AdmissionController,
}

impl<A> GuardedHttpApp<A> {
    pub(crate) fn new(inner: A, admission: AdmissionController) -> Self {
        Self {
            inner: Arc::new(inner),
            admission,
        }
    }
}

#[async_trait]
impl<A> HttpServerApp for GuardedHttpApp<A>
where
    A: HttpServerApp + Send + Sync + 'static,
{
    async fn process_new_http(
        self: &Arc<Self>,
        session: ServerSession,
        shutdown: &ShutdownWatch,
    ) -> Option<ReusedHttpStream> {
        let _connection = self.admission.try_acquire_connection().ok()?;
        self.inner.process_new_http(session, shutdown).await
    }

    fn server_options(&self) -> Option<&HttpServerOptions> {
        self.inner.server_options()
    }

    async fn http_cleanup(&self) {
        self.inner.http_cleanup().await;
    }
}
