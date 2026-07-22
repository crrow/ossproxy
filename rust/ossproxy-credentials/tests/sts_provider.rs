use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime},
};

use async_trait::async_trait;
use ossproxy_core::SigningCredentials;
use ossproxy_credentials::{
    BoxError, CredentialProvider, StsClient, StsProvider, StsProviderSettings,
};
use tokio::{
    sync::{Notify, watch},
    time::timeout,
};

struct FakeStsClient {
    acquisitions: Arc<AtomicUsize>,
}

#[async_trait]
impl StsClient for FakeStsClient {
    async fn acquire(&self) -> Result<SigningCredentials, BoxError> {
        let generation = self.acquisitions.fetch_add(1, Ordering::Relaxed) + 1;
        Ok(SigningCredentials::temporary(
            format!("access-{generation}"),
            format!("secret-{generation}"),
            format!("session-{generation}"),
            SystemTime::now() + Duration::from_secs(2),
            format!("generation-{generation}"),
        )?)
    }
}

#[tokio::test]
async fn publishes_initial_readiness_and_stops_on_supervised_shutdown() {
    let acquisitions = Arc::new(AtomicUsize::new(0));
    let provider = Arc::new(
        StsProvider::new(
            FakeStsClient {
                acquisitions: Arc::clone(&acquisitions),
            },
            StsProviderSettings {
                request_timeout: Duration::from_secs(1),
                refresh_before: Duration::from_secs(1),
                maximum_jitter: Duration::ZERO,
                retry_initial: Duration::from_millis(10),
                retry_maximum: Duration::from_millis(50),
                minimum_accepted_ttl: Duration::from_millis(100),
            },
        )
        .expect("valid refresh settings"),
    );
    let mut readiness = provider.readiness();
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let task_provider = Arc::clone(&provider);
    let task = tokio::spawn(async move { task_provider.run(shutdown_rx).await });

    timeout(Duration::from_secs(1), async {
        while !*readiness.borrow() {
            readiness
                .changed()
                .await
                .expect("readiness sender remains alive");
        }
    })
    .await
    .expect("initial STS generation becomes ready");

    let snapshot = provider
        .snapshot(SystemTime::now(), Duration::from_secs(1))
        .expect("published generation satisfies request guard");
    assert_eq!(snapshot.generation(), "generation-1");
    assert_eq!(acquisitions.load(Ordering::Relaxed), 1);

    shutdown_tx.send_replace(true);
    timeout(Duration::from_secs(1), task)
        .await
        .expect("refresh task observes shutdown")
        .expect("refresh task exits without panic");
}

struct HungStsClient {
    started: Arc<Notify>,
}

#[async_trait]
impl StsClient for HungStsClient {
    async fn acquire(&self) -> Result<SigningCredentials, BoxError> {
        self.started.notify_one();
        std::future::pending().await
    }
}

#[tokio::test]
async fn shutdown_cancels_an_in_progress_control_plane_exchange() {
    let started = Arc::new(Notify::new());
    let provider = Arc::new(
        StsProvider::new(
            HungStsClient {
                started: Arc::clone(&started),
            },
            StsProviderSettings {
                request_timeout: Duration::from_mins(1),
                ..StsProviderSettings::default()
            },
        )
        .expect("valid refresh settings"),
    );
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let task_provider = Arc::clone(&provider);
    let task = tokio::spawn(async move { task_provider.run(shutdown_rx).await });
    timeout(Duration::from_secs(1), started.notified())
        .await
        .expect("control-plane exchange starts");

    shutdown_tx.send_replace(true);
    timeout(Duration::from_secs(1), task)
        .await
        .expect("shutdown does not wait for the STS request timeout")
        .expect("refresh task exits without panic");
}
