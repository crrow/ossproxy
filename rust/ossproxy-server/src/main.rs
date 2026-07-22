mod config;

use std::{error::Error, sync::Arc};

use async_trait::async_trait;
use config::{Config, CredentialMode};
use ossproxy_credentials::{CredentialProvider, HttpStsClient, StaticProvider, StsProvider};
use ossproxy_proxy::OssProxyService;
use pingora::{
    server::{Server, ShutdownWatch, configuration::ServerConf},
    services::{
        ServiceReadyNotifier,
        background::{BackgroundService, background_service},
    },
};
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env())
        .json()
        .try_init()?;

    let config = Config::from_env()?;
    let (credentials, sts_provider): (
        Arc<dyn CredentialProvider>,
        Option<Arc<StsProvider<HttpStsClient>>>,
    ) = match config.credential_mode {
        CredentialMode::StaticDev(credentials) => {
            warn!("using StaticProvider; configure StsProvider before production deployment");
            (Arc::new(StaticProvider::new(credentials)), None)
        }
        CredentialMode::StsHttp { client, settings } => {
            let provider = Arc::new(StsProvider::new(client, settings)?);
            (provider.clone(), Some(provider))
        }
    };
    let ossproxy = OssProxyService::new(config.backend, credentials, config.proxy)?;

    let mut pingora: ServerConf =
        ServerConf::new().ok_or("failed to initialize Pingora configuration")?;
    // Retrying a partially forwarded upload can duplicate a non-idempotent S3 operation.
    // Pingora counts the first attempt in this value; one means no replay.
    pingora.max_retries = 1;
    pingora.threads = config.worker_threads;
    pingora.upstream_keepalive_pool_size = config.upstream_keepalive_pool_size;
    pingora.grace_period_seconds = Some(5);
    pingora.graceful_shutdown_timeout_seconds = Some(30);
    let mut server = Server::new_with_opt_and_conf(None, pingora);
    server.bootstrap();
    let credential_readiness = sts_provider.map(|provider| {
        server.add_service(background_service(
            "OSSProxy STS credential refresh",
            StsRefreshService { provider },
        ))
    });
    ossproxy.install(
        &mut server,
        config.data_listen,
        config.admin_listen,
        credential_readiness.as_ref(),
    );
    info!(
        data_listen = %config.data_listen,
        admin_listen = %config.admin_listen,
        worker_threads = config.worker_threads,
        upstream_keepalive_pool_size = config.upstream_keepalive_pool_size,
        max_downstream_connections = config.proxy.resources.max_downstream_connections,
        max_in_flight_requests = config.proxy.resources.max_in_flight_requests,
        maximum_request_header_bytes = config.proxy.resources.maximum_request_header_bytes,
        maximum_post_form_metadata_bytes = config
            .proxy
            .resources
            .maximum_post_form_metadata_bytes,
        "OSSProxy sidecar starting"
    );
    server.run_forever()
}

struct StsRefreshService {
    provider: Arc<StsProvider<HttpStsClient>>,
}

#[async_trait]
impl BackgroundService for StsRefreshService {
    async fn start_with_ready_notifier(
        &self,
        shutdown: ShutdownWatch,
        ready_notifier: ServiceReadyNotifier,
    ) {
        let mut readiness = self.provider.readiness();
        let refresh = self.provider.run(shutdown);
        tokio::pin!(refresh);

        if !*readiness.borrow() {
            loop {
                tokio::select! {
                    () = &mut refresh => return,
                    changed = readiness.changed() => {
                        if changed.is_err() {
                            return;
                        }
                        if *readiness.borrow() {
                            break;
                        }
                    }
                }
            }
        }
        ready_notifier.notify_ready();
        refresh.await;
    }
}
