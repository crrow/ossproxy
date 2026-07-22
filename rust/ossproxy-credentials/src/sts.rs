use std::{
    collections::hash_map::RandomState,
    error::Error,
    hash::BuildHasher,
    sync::Arc,
    time::{Duration, SystemTime},
};

use async_trait::async_trait;
use ossproxy_core::SigningCredentials;
use tokio::{
    sync::watch,
    time::{sleep, timeout},
};
use tracing::{info, warn};

use crate::{CredentialProvider, ProviderError, RotatingProvider, StsProviderConfigError};

pub type BoxError = Box<dyn Error + Send + Sync + 'static>;

/// Adapter interface implemented by the central api-server client.
#[async_trait]
pub trait StsClient: Send + Sync + 'static {
    /// Acquires a fresh temporary credential generation.
    ///
    /// # Errors
    ///
    /// Returns a transport or control-plane error. Implementations must not
    /// include credential secrets in the error text.
    async fn acquire(&self) -> Result<SigningCredentials, BoxError>;
}

#[derive(Clone, Debug)]
pub struct StsProviderSettings {
    pub request_timeout: Duration,
    pub refresh_before: Duration,
    pub maximum_jitter: Duration,
    pub retry_initial: Duration,
    pub retry_maximum: Duration,
    pub minimum_accepted_ttl: Duration,
}

impl Default for StsProviderSettings {
    fn default() -> Self {
        Self {
            request_timeout: Duration::from_secs(5),
            refresh_before: Duration::from_mins(5),
            maximum_jitter: Duration::from_secs(30),
            retry_initial: Duration::from_secs(1),
            retry_maximum: Duration::from_secs(30),
            minimum_accepted_ttl: Duration::from_mins(1),
        }
    }
}

impl StsProviderSettings {
    fn validate(&self) -> Result<(), StsProviderConfigError> {
        for (name, duration) in [
            ("request_timeout", self.request_timeout),
            ("refresh_before", self.refresh_before),
            ("retry_initial", self.retry_initial),
            ("retry_maximum", self.retry_maximum),
            ("minimum_accepted_ttl", self.minimum_accepted_ttl),
        ] {
            if duration.is_zero() {
                return Err(StsProviderConfigError::ZeroDuration(name));
            }
        }
        if self.retry_initial > self.retry_maximum {
            return Err(StsProviderConfigError::InvalidRetryRange);
        }
        Ok(())
    }
}

/// Proactively refreshed STS provider driven by a single Tokio task.
pub struct StsProvider<C> {
    client: C,
    current: RotatingProvider,
    ready: watch::Sender<bool>,
    jitter_state: RandomState,
    settings: StsProviderSettings,
}

impl<C> StsProvider<C>
where
    C: StsClient,
{
    /// Creates an STS provider. Call [`Self::run`] from a supervised Tokio task.
    ///
    /// # Errors
    ///
    /// Returns [`StsProviderConfigError`] when a required duration is zero.
    pub fn new(client: C, settings: StsProviderSettings) -> Result<Self, StsProviderConfigError> {
        settings.validate()?;
        let (ready, _) = watch::channel(false);
        Ok(Self {
            client,
            current: RotatingProvider::new(),
            ready,
            jitter_state: RandomState::new(),
            settings,
        })
    }

    /// Subscribes to initial credential readiness for service lifecycle wiring.
    #[must_use]
    pub fn readiness(&self) -> watch::Receiver<bool> {
        self.ready.subscribe()
    }

    /// Runs acquisition, proactive refresh, jitter, and retry until shutdown.
    pub async fn run(&self, mut shutdown: watch::Receiver<bool>) {
        let mut retry_delay = self.settings.retry_initial;
        loop {
            if *shutdown.borrow() {
                return;
            }

            let acquired = tokio::select! {
                acquired = timeout(self.settings.request_timeout, self.client.acquire()) => acquired,
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        return;
                    }
                    continue;
                }
            };
            let now = SystemTime::now();
            let mut refresh_succeeded = false;
            let next_delay = match acquired {
                Ok(Ok(credentials))
                    if credentials.is_usable_at(now, self.settings.minimum_accepted_ttl) =>
                {
                    let generation = Arc::<str>::from(credentials.generation());
                    let expires_at = credentials.expires_at();
                    let delay =
                        refresh_delay(&credentials, now, &self.settings, &self.jitter_state);
                    match self.current.publish(credentials, now) {
                        Ok(()) => {
                            self.ready.send_replace(true);
                            refresh_succeeded = true;
                            info!(
                                %generation,
                                ?expires_at,
                                refresh_after_seconds = delay.as_secs(),
                                "STS credential generation published"
                            );
                            retry_delay = self.settings.retry_initial;
                            delay
                        }
                        Err(error) => {
                            warn!(%error, "STS credential generation rejected");
                            retry_delay
                        }
                    }
                }
                Ok(Ok(credentials)) => {
                    warn!(
                        generation = credentials.generation(),
                        expires_at = ?credentials.expires_at(),
                        "STS response lifetime is below the configured minimum"
                    );
                    retry_delay
                }
                Ok(Err(error)) => {
                    warn!(%error, "STS acquisition failed");
                    retry_delay
                }
                Err(_) => {
                    warn!("STS acquisition timed out");
                    retry_delay
                }
            };

            if wait_or_shutdown(next_delay, &mut shutdown).await {
                return;
            }
            if !refresh_succeeded {
                retry_delay = retry_delay
                    .checked_mul(2)
                    .unwrap_or(self.settings.retry_maximum)
                    .min(self.settings.retry_maximum);
            }
        }
    }
}

impl<C> CredentialProvider for StsProvider<C>
where
    C: StsClient,
{
    fn snapshot(
        &self,
        now: SystemTime,
        minimum_validity: Duration,
    ) -> Result<Arc<SigningCredentials>, ProviderError> {
        self.current.snapshot(now, minimum_validity)
    }
}

async fn wait_or_shutdown(delay: Duration, shutdown: &mut watch::Receiver<bool>) -> bool {
    tokio::select! {
        changed = shutdown.changed() => changed.is_err() || *shutdown.borrow(),
        () = sleep(delay) => false,
    }
}

fn refresh_delay(
    credentials: &SigningCredentials,
    now: SystemTime,
    settings: &StsProviderSettings,
    jitter_state: &RandomState,
) -> Duration {
    let remaining = credentials
        .expires_at()
        .and_then(|expiry| expiry.duration_since(now).ok())
        .unwrap_or(Duration::ZERO);
    let jitter = stable_jitter(
        credentials.generation(),
        settings.maximum_jitter,
        jitter_state,
    );
    let preferred_lead = settings.refresh_before.saturating_add(jitter);
    let lead = preferred_lead.min(remaining / 2);
    remaining.saturating_sub(lead)
}

fn stable_jitter(generation: &str, maximum: Duration, state: &RandomState) -> Duration {
    let maximum_millis = u64::try_from(maximum.as_millis()).unwrap_or(u64::MAX);
    if maximum_millis == 0 {
        return Duration::ZERO;
    }
    Duration::from_millis(state.hash_one(generation) % maximum_millis.saturating_add(1))
}
