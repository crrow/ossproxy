use std::{
    sync::Arc,
    time::{Duration, SystemTime},
};

use arc_swap::ArcSwapOption;
use ossproxy_core::SigningCredentials;

use crate::{CredentialProvider, ProviderError, PublishError, provider::validate_snapshot};

/// Lock-free provider updated by an STS control-plane adapter.
#[derive(Default)]
pub struct RotatingProvider {
    current: ArcSwapOption<SigningCredentials>,
}

impl RotatingProvider {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Atomically replaces the current STS generation after validating it.
    ///
    /// # Errors
    ///
    /// Returns [`PublishError`] for non-expiring or already expired credentials.
    pub fn publish(
        &self,
        credentials: SigningCredentials,
        now: SystemTime,
    ) -> Result<(), PublishError> {
        if credentials.expires_at().is_none() {
            return Err(PublishError::NotTemporary);
        }
        if !credentials.is_usable_at(now, Duration::ZERO) {
            return Err(PublishError::Expired);
        }
        self.current.store(Some(Arc::new(credentials)));
        Ok(())
    }
}

impl CredentialProvider for RotatingProvider {
    fn snapshot(
        &self,
        now: SystemTime,
        minimum_validity: Duration,
    ) -> Result<Arc<SigningCredentials>, ProviderError> {
        let credentials = self.current.load_full().ok_or(ProviderError::NotReady)?;
        validate_snapshot(credentials, now, minimum_validity)
    }
}
