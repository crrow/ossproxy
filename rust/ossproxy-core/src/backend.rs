use std::sync::Arc;

use http::{Uri, uri::Scheme};

use crate::BackendError;

/// Immutable location and signing scope for one S3-compatible backend.
#[derive(Clone, Debug)]
pub struct Backend {
    endpoint: Uri,
    region: Arc<str>,
}

impl Backend {
    /// Creates a backend from an HTTP(S) origin and non-empty signing region.
    ///
    /// # Errors
    ///
    /// Returns [`BackendError`] when the endpoint is not a bare HTTP(S) origin
    /// or the signing region is empty.
    pub fn new(endpoint: Uri, region: impl Into<Arc<str>>) -> Result<Self, BackendError> {
        let scheme = endpoint.scheme();
        let authority = endpoint.authority();
        let valid_origin = matches!(scheme, Some(value) if value == &Scheme::HTTP || value == &Scheme::HTTPS)
            && authority.is_some_and(|value| !value.as_str().contains('@'))
            && endpoint.query().is_none()
            && matches!(endpoint.path(), "" | "/");
        if !valid_origin {
            return Err(BackendError::InvalidEndpoint);
        }

        let region = region.into();
        if region.is_empty() {
            return Err(BackendError::EmptyRegion);
        }
        if !region
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        {
            return Err(BackendError::InvalidRegion);
        }
        Ok(Self { endpoint, region })
    }

    #[must_use]
    pub fn endpoint(&self) -> &Uri {
        &self.endpoint
    }

    #[must_use]
    pub fn region(&self) -> &str {
        &self.region
    }
}
