use std::{
    sync::Arc,
    time::{Duration, SystemTime},
};

use ossproxy_core::SigningCredentials;

use crate::{CredentialProvider, ProviderError, provider::validate_snapshot};

/// Local-development adapter backed by a single non-rotating identity.
pub struct StaticProvider {
    credentials: Arc<SigningCredentials>,
}

impl StaticProvider {
    #[must_use]
    pub fn new(credentials: SigningCredentials) -> Self {
        Self {
            credentials: Arc::new(credentials),
        }
    }
}

impl CredentialProvider for StaticProvider {
    fn snapshot(
        &self,
        now: SystemTime,
        minimum_validity: Duration,
    ) -> Result<Arc<SigningCredentials>, ProviderError> {
        validate_snapshot(Arc::clone(&self.credentials), now, minimum_validity)
    }
}
