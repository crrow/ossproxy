use std::{
    sync::Arc,
    time::{Duration, SystemTime},
};

use aws_credential_types::Credentials;

use crate::CredentialsError;

/// Immutable credentials used by a request from snapshot through final signing.
#[derive(Clone)]
pub struct SigningCredentials {
    identity: Credentials,
    expires_at: Option<SystemTime>,
    generation: Arc<str>,
}

impl std::fmt::Debug for SigningCredentials {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SigningCredentials")
            .field("expires_at", &self.expires_at)
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

impl SigningCredentials {
    /// Creates credentials acquired from an STS exchange.
    ///
    /// # Errors
    ///
    /// Returns [`CredentialsError`] when a required credential field is empty.
    pub fn temporary(
        access_key_id: impl Into<String>,
        secret_access_key: impl Into<String>,
        session_token: impl Into<String>,
        expires_at: SystemTime,
        generation: impl Into<Arc<str>>,
    ) -> Result<Self, CredentialsError> {
        let session_token = session_token.into();
        if session_token.is_empty() {
            return Err(CredentialsError::EmptyField("session_token"));
        }
        Self::new(
            access_key_id.into(),
            secret_access_key.into(),
            Some(session_token),
            Some(expires_at),
            generation.into(),
            "ossproxy sts provider",
        )
    }

    /// Creates non-expiring credentials for local development adapters only.
    ///
    /// # Errors
    ///
    /// Returns [`CredentialsError`] when a required credential field is empty.
    pub fn static_for_dev(
        access_key_id: impl Into<String>,
        secret_access_key: impl Into<String>,
        session_token: Option<String>,
    ) -> Result<Self, CredentialsError> {
        Self::new(
            access_key_id.into(),
            secret_access_key.into(),
            session_token,
            None,
            Arc::from("static-dev"),
            "ossproxy static dev provider",
        )
    }

    fn new(
        access_key_id: String,
        secret_access_key: String,
        session_token: Option<String>,
        expires_at: Option<SystemTime>,
        generation: Arc<str>,
        provider_name: &'static str,
    ) -> Result<Self, CredentialsError> {
        if access_key_id.is_empty() {
            return Err(CredentialsError::EmptyField("access_key_id"));
        }
        if secret_access_key.is_empty() {
            return Err(CredentialsError::EmptyField("secret_access_key"));
        }
        if generation.is_empty() {
            return Err(CredentialsError::EmptyField("generation"));
        }
        Ok(Self {
            identity: Credentials::new(
                access_key_id,
                secret_access_key,
                session_token,
                expires_at,
                provider_name,
            ),
            expires_at,
            generation,
        })
    }

    #[must_use]
    pub fn expires_at(&self) -> Option<SystemTime> {
        self.expires_at
    }

    #[must_use]
    pub fn generation(&self) -> &str {
        &self.generation
    }

    #[must_use]
    pub fn is_usable_at(&self, now: SystemTime, minimum_validity: Duration) -> bool {
        self.expires_at.is_none_or(|expiry| {
            now.checked_add(minimum_validity)
                .is_some_and(|required_until| expiry > required_until)
        })
    }

    pub(crate) fn identity(&self) -> &Credentials {
        &self.identity
    }
}
