use std::{net::SocketAddr, sync::Arc};

use ossproxy_core::{Backend, RequestMetrics};
use ossproxy_credentials::CredentialProvider;
use pingora::{
    apps::{HttpServerOptions, http_app::HttpServer},
    proxy::HttpProxy,
    server::Server,
    services::{ServiceHandle, background::background_service, listening::Service},
};

use crate::{
    ProxySettings,
    admin::AdminApp,
    admission::AdmissionController,
    backend::{BackendResolver, BackendTable},
    downstream::GuardedHttpApp,
    proxy::OssProxy,
};
use thiserror::Error;

/// A complete Pingora module: data plane, DNS lifecycle, and local admin plane.
pub struct OssProxyService {
    proxy: OssProxy,
    resolver: BackendResolver,
    admin: AdminApp,
    admission: AdmissionController,
    data_plane_options: HttpServerOptions,
}

impl OssProxyService {
    /// Builds the data plane and its supporting background/admin modules.
    ///
    /// # Errors
    ///
    /// Returns [`ProxyConfigError`] when a timeout or refresh duration is zero.
    pub fn new(
        backend: Backend,
        credentials: Arc<dyn CredentialProvider>,
        settings: ProxySettings,
    ) -> Result<Self, ProxyConfigError> {
        settings.validate()?;
        let routes = BackendTable::default();
        let metrics = Arc::new(RequestMetrics::default());
        let admission = AdmissionController::new(
            settings.resources.max_downstream_connections,
            settings.resources.max_in_flight_requests,
        );
        let resolver =
            BackendResolver::new(backend.clone(), routes.clone(), settings.backend_transport);
        let proxy = OssProxy::new(
            backend,
            routes.clone(),
            Arc::clone(&credentials),
            Arc::clone(&metrics),
            admission.clone(),
            settings,
        );
        let admin = AdminApp::new(
            routes,
            credentials,
            metrics,
            admission.clone(),
            settings.minimum_credential_validity,
        );
        let mut data_plane_options = HttpServerOptions::default();
        data_plane_options.keepalive_request_limit =
            Some(settings.downstream.keepalive_request_limit);
        Ok(Self {
            proxy,
            resolver,
            admin,
            admission,
            data_plane_options,
        })
    }

    /// Installs all `OSSProxy` services into Pingora's Tokio-managed lifecycle.
    pub fn install(
        self,
        server: &mut Server,
        data_listen: SocketAddr,
        admin_listen: SocketAddr,
        credential_readiness: Option<&ServiceHandle>,
    ) {
        let resolver = server.add_service(background_service(
            "OSSProxy backend resolver",
            self.resolver,
        ));

        let mut proxy = HttpProxy::new(self.proxy, Arc::clone(&server.configuration));
        proxy.server_options = Some(self.data_plane_options);
        proxy.handle_init_modules();
        let data_plane_app = GuardedHttpApp::new(proxy, self.admission);
        let mut data_plane = Service::new("OSSProxy data plane".to_owned(), data_plane_app);
        data_plane.add_tcp(&data_listen.to_string());
        let data_plane = server.add_service(data_plane);
        data_plane.add_dependency(&resolver);
        if let Some(credential_readiness) = credential_readiness {
            data_plane.add_dependency(credential_readiness);
        }

        let admin_app = HttpServer::new_app(self.admin);
        let mut admin = Service::new("OSSProxy admin".to_owned(), admin_app);
        admin.add_tcp(&admin_listen.to_string());
        server.add_service(admin);
    }
}

#[derive(Debug, Error)]
pub enum ProxyConfigError {
    #[error("proxy duration {0} must be greater than zero")]
    ZeroDuration(&'static str),
    #[error("proxy limit {0} must be greater than zero")]
    ZeroLimit(&'static str),
    #[error(
        "max_downstream_connections ({connections}) must be at least max_in_flight_requests ({requests})"
    )]
    ConnectionLimitBelowRequestLimit { connections: usize, requests: usize },
    #[error(
        "total_connect_timeout ({total_connect_timeout:?}) must be at least connect_timeout ({connect_timeout:?})"
    )]
    TotalConnectTimeoutBelowConnectTimeout {
        connect_timeout: std::time::Duration,
        total_connect_timeout: std::time::Duration,
    },
}
