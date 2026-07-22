use std::{
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use arc_swap::ArcSwapOption;
use async_trait::async_trait;
use http::HeaderValue;
use ossproxy_core::Backend;
use pingora::{
    prelude::HttpPeer,
    server::ShutdownWatch,
    services::{ServiceReadyNotifier, background::BackgroundService},
};
use thiserror::Error;
use tokio::time::{MissedTickBehavior, interval, sleep, timeout};
use tracing::{info, warn};

use crate::BackendTransportSettings;

const MAX_RESOLVED_BACKEND_ADDRESSES: usize = 64;

pub(crate) struct ResolvedBackend {
    peers: Box<[HttpPeer]>,
    next_peer: AtomicUsize,
    pub(crate) host_header: HeaderValue,
}

impl ResolvedBackend {
    pub(crate) fn next_peer(&self) -> HttpPeer {
        let index = self.next_peer.fetch_add(1, Ordering::Relaxed) % self.peers.len();
        self.peers[index].clone()
    }
}

#[derive(Clone, Default)]
pub(crate) struct BackendTable {
    current: Arc<ArcSwapOption<ResolvedBackend>>,
}

impl BackendTable {
    pub(crate) fn snapshot(&self) -> Option<Arc<ResolvedBackend>> {
        self.current.load_full()
    }

    pub(crate) fn is_ready(&self) -> bool {
        self.current.load().is_some()
    }

    fn publish(&self, backend: ResolvedBackend) {
        self.current.store(Some(Arc::new(backend)));
    }
}

pub(crate) struct BackendResolver {
    backend: Backend,
    table: BackendTable,
    settings: BackendTransportSettings,
}

impl BackendResolver {
    pub(crate) fn new(
        backend: Backend,
        table: BackendTable,
        settings: BackendTransportSettings,
    ) -> Self {
        Self {
            backend,
            table,
            settings,
        }
    }

    async fn resolve_and_publish(&self) -> Result<usize, ResolveError> {
        let authority = self
            .backend
            .endpoint()
            .authority()
            .ok_or(ResolveError::MissingAuthority)?;
        let host = authority.host();
        let tls = self.backend.endpoint().scheme_str() == Some("https");
        let port = authority.port_u16().unwrap_or(if tls { 443 } else { 80 });
        let lookup = timeout(
            self.settings.dns_lookup_timeout,
            tokio::net::lookup_host((host, port)),
        )
        .await
        .map_err(|_| ResolveError::LookupTimeout)?
        .map_err(ResolveError::Lookup)?;
        let mut addresses: Vec<SocketAddr> = lookup
            .take(MAX_RESOLVED_BACKEND_ADDRESSES.saturating_add(1))
            .collect();
        if addresses.len() > MAX_RESOLVED_BACKEND_ADDRESSES {
            return Err(ResolveError::TooManyAddresses);
        }
        addresses.sort_unstable();
        addresses.dedup();
        if addresses.is_empty() {
            return Err(ResolveError::NoAddresses);
        }

        let peers = addresses
            .iter()
            .map(|address| {
                let mut peer = HttpPeer::new(*address, tls, host.to_owned());
                peer.options.connection_timeout = Some(self.settings.connect_timeout);
                peer.options.total_connection_timeout = Some(self.settings.total_connect_timeout);
                peer.options.read_timeout = Some(self.settings.read_timeout);
                peer.options.write_timeout = Some(self.settings.write_timeout);
                peer.options.idle_timeout = Some(self.settings.idle_timeout);
                peer
            })
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let host_header =
            HeaderValue::from_str(authority.as_str()).map_err(ResolveError::InvalidHostHeader)?;
        let count = peers.len();
        self.table.publish(ResolvedBackend {
            peers,
            next_peer: AtomicUsize::new(0),
            host_header,
        });
        Ok(count)
    }

    async fn wait_for_initial_route(&self, shutdown: &mut ShutdownWatch) -> bool {
        loop {
            match self.resolve_and_publish().await {
                Ok(addresses) => {
                    info!(
                        endpoint = %self.backend.endpoint(),
                        addresses,
                        "backend route is ready"
                    );
                    return true;
                }
                Err(error) => {
                    warn!(
                        endpoint = %self.backend.endpoint(),
                        %error,
                        "backend resolution failed; retrying"
                    );
                }
            }

            tokio::select! {
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        return false;
                    }
                }
                () = sleep(self.settings.dns_retry_interval) => {}
            }
        }
    }
}

#[async_trait]
impl BackgroundService for BackendResolver {
    async fn start_with_ready_notifier(
        &self,
        mut shutdown: ShutdownWatch,
        ready_notifier: ServiceReadyNotifier,
    ) {
        if !self.wait_for_initial_route(&mut shutdown).await {
            return;
        }
        ready_notifier.notify_ready();

        let mut refresh = interval(self.settings.dns_refresh_interval);
        refresh.set_missed_tick_behavior(MissedTickBehavior::Delay);
        refresh.tick().await;
        loop {
            tokio::select! {
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        return;
                    }
                }
                _ = refresh.tick() => {
                    match self.resolve_and_publish().await {
                        Ok(addresses) => {
                            tracing::debug!(
                                endpoint = %self.backend.endpoint(),
                                addresses,
                                "backend route refreshed"
                            );
                        }
                        Err(error) => {
                            warn!(
                                endpoint = %self.backend.endpoint(),
                                %error,
                                "backend route refresh failed; retaining previous route"
                            );
                        }
                    }
                }
            }
        }
    }
}

#[derive(Debug, Error)]
enum ResolveError {
    #[error("backend endpoint has no authority")]
    MissingAuthority,
    #[error("backend DNS lookup failed")]
    Lookup(#[source] std::io::Error),
    #[error("backend DNS lookup timed out")]
    LookupTimeout,
    #[error("backend DNS lookup returned more than 64 addresses")]
    TooManyAddresses,
    #[error("backend DNS lookup returned no addresses")]
    NoAddresses,
    #[error("backend authority cannot be represented as a Host header")]
    InvalidHostHeader(#[source] http::header::InvalidHeaderValue),
}
