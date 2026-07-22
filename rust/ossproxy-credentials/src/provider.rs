use std::{
    sync::Arc,
    time::{Duration, SystemTime},
};

use ossproxy_core::SigningCredentials;

use crate::ProviderError;

/// The seam between credential acquisition and the proxy hot path.
pub trait CredentialProvider: Send + Sync {
    /// Returns one immutable generation suitable for the entire request.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError`] when no generation is ready or the current
    /// generation is inside the caller's expiry guard.
    fn snapshot(
        &self,
        now: SystemTime,
        minimum_validity: Duration,
    ) -> Result<Arc<SigningCredentials>, ProviderError>;
}

pub(crate) fn validate_snapshot(
    credentials: Arc<SigningCredentials>,
    now: SystemTime,
    minimum_validity: Duration,
) -> Result<Arc<SigningCredentials>, ProviderError> {
    if credentials.is_usable_at(now, minimum_validity) {
        return Ok(credentials);
    }
    Err(ProviderError::InsufficientValidity {
        generation: Arc::from(credentials.generation()),
        expires_at: credentials.expires_at(),
    })
}
