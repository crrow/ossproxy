use std::{sync::Arc, time::SystemTime};

use async_trait::async_trait;
use http::{Method, Response, StatusCode, header};
use ossproxy_core::{RequestMetrics, S3Operation};
use ossproxy_credentials::CredentialProvider;
use pingora::{apps::http_app::ServeHttp, protocols::http::ServerSession};

use crate::{admission::AdmissionController, backend::BackendTable};

pub(crate) struct AdminApp {
    routes: BackendTable,
    credentials: Arc<dyn CredentialProvider>,
    metrics: Arc<RequestMetrics>,
    admission: AdmissionController,
    minimum_credential_validity: std::time::Duration,
}

impl AdminApp {
    pub(crate) fn new(
        routes: BackendTable,
        credentials: Arc<dyn CredentialProvider>,
        metrics: Arc<RequestMetrics>,
        admission: AdmissionController,
        minimum_credential_validity: std::time::Duration,
    ) -> Self {
        Self {
            routes,
            credentials,
            metrics,
            admission,
            minimum_credential_validity,
        }
    }

    fn is_ready(&self) -> bool {
        self.routes.is_ready()
            && self
                .credentials
                .snapshot(SystemTime::now(), self.minimum_credential_validity)
                .is_ok()
    }

    fn metrics_body(&self) -> Vec<u8> {
        let snapshot = self.metrics.snapshot();
        let admission = self.admission.snapshot();
        let mut body = String::with_capacity(1024);
        append_metric(&mut body, "ossproxy_requests_total", snapshot.requests);
        append_metric(&mut body, "ossproxy_failures_total", snapshot.failures);
        append_metric(
            &mut body,
            "ossproxy_request_bytes_total",
            snapshot.request_bytes,
        );
        append_metric(
            &mut body,
            "ossproxy_downstream_connection_limit",
            admission.connection_limit as u64,
        );
        append_metric(
            &mut body,
            "ossproxy_downstream_connections_active",
            admission.connections_active as u64,
        );
        append_metric(
            &mut body,
            "ossproxy_downstream_connections_high_watermark",
            admission.connection_high_watermark as u64,
        );
        append_metric(
            &mut body,
            "ossproxy_downstream_connection_rejections_total",
            admission.connection_rejections,
        );
        append_metric(
            &mut body,
            "ossproxy_request_admission_limit",
            admission.request_limit as u64,
        );
        append_metric(
            &mut body,
            "ossproxy_requests_active",
            admission.requests_active as u64,
        );
        append_metric(
            &mut body,
            "ossproxy_requests_active_high_watermark",
            admission.request_high_watermark as u64,
        );
        append_metric(
            &mut body,
            "ossproxy_admission_rejections_total",
            admission.overload_rejections,
        );
        append_metric(
            &mut body,
            "ossproxy_header_rejections_total",
            admission.header_rejections,
        );
        append_metric(
            &mut body,
            "ossproxy_response_bytes_total",
            snapshot.response_bytes,
        );
        append_metric(
            &mut body,
            "ossproxy_latency_micros_total",
            snapshot.latency_micros,
        );
        for operation in S3Operation::ALL {
            use std::fmt::Write as _;
            let _ = writeln!(
                body,
                "ossproxy_operation_requests_total{{operation=\"{}\"}} {}",
                operation.as_str(),
                snapshot.operations[operation.as_index()]
            );
        }
        body.into_bytes()
    }
}

#[async_trait]
impl ServeHttp for AdminApp {
    async fn response(&self, session: &mut ServerSession) -> Response<Vec<u8>> {
        if session.req_header().method != Method::GET {
            return response(
                StatusCode::METHOD_NOT_ALLOWED,
                b"method not allowed\n".to_vec(),
            );
        }
        match session.req_header().uri.path() {
            "/live" => response(StatusCode::OK, b"ok\n".to_vec()),
            "/ready" if self.is_ready() => response(StatusCode::OK, b"ready\n".to_vec()),
            "/ready" => response(StatusCode::SERVICE_UNAVAILABLE, b"not ready\n".to_vec()),
            "/metrics" => {
                let body = self.metrics_body();
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/plain; version=0.0.4")
                    .header(header::CONTENT_LENGTH, body.len())
                    .body(body)
                    .expect("static admin response is valid")
            }
            _ => response(StatusCode::NOT_FOUND, b"not found\n".to_vec()),
        }
    }
}

fn append_metric(body: &mut String, name: &str, value: u64) {
    use std::fmt::Write as _;
    let _ = writeln!(body, "{name} {value}");
}

fn response(status: StatusCode, body: Vec<u8>) -> Response<Vec<u8>> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .header(header::CONTENT_LENGTH, body.len())
        .body(body)
        .expect("static admin response is valid")
}
