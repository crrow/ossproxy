use std::{sync::Arc, time::Instant};

use ossproxy_core::{S3Operation, SigningCredentials};

use crate::admission::AdmissionPermit;
use crate::backend::ResolvedBackend;

pub(crate) struct RequestContext {
    pub(crate) admission: Option<AdmissionPermit>,
    pub(crate) backend: Option<Arc<ResolvedBackend>>,
    pub(crate) credentials: Option<Arc<SigningCredentials>>,
    pub(crate) operation: S3Operation,
    pub(crate) browser_post: bool,
    pub(crate) started_at: Instant,
    pub(crate) request_bytes: u64,
    pub(crate) replayed_request_bytes: u64,
    pub(crate) response_bytes: u64,
    pub(crate) status: Option<u16>,
}

impl Default for RequestContext {
    fn default() -> Self {
        Self {
            admission: None,
            backend: None,
            credentials: None,
            operation: S3Operation::Other,
            browser_post: false,
            started_at: Instant::now(),
            request_bytes: 0,
            replayed_request_bytes: 0,
            response_bytes: 0,
            status: None,
        }
    }
}
