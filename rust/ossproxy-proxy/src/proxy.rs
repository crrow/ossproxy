use std::{sync::Arc, time::SystemTime};

use async_trait::async_trait;
use bytes::Bytes;
use ossproxy_core::{
    Backend, RequestMetrics, RequestRecord, classify_operation_with_headers, s3_signing_headers,
};
use ossproxy_credentials::CredentialProvider;
use pingora::{
    http::{RequestHeader, ResponseHeader},
    prelude::{Error, ErrorType, HttpPeer, Result},
    proxy::{ProxyHttp, Session},
};

use crate::{
    DownstreamSettings, ProxySettings,
    admission::AdmissionController,
    backend::BackendTable,
    context::RequestContext,
    post_form::{BodyAction, BrowserPostRewriter},
};

const UNAVAILABLE_BODY: &[u8] = br#"<?xml version="1.0" encoding="UTF-8"?>
<Error><Code>ServiceUnavailable</Code><Message>OSSProxy is not ready</Message></Error>"#;
const OVERLOADED_BODY: &[u8] = br#"<?xml version="1.0" encoding="UTF-8"?>
<Error><Code>SlowDown</Code><Message>Reduce your request rate</Message></Error>"#;
const HEADER_TOO_LARGE_BODY: &[u8] = br#"<?xml version="1.0" encoding="UTF-8"?>
<Error><Code>RequestHeaderSectionTooLarge</Code><Message>Request headers exceed the configured limit</Message></Error>"#;
const INVALID_BROWSER_POST_BODY: &[u8] = br#"<?xml version="1.0" encoding="UTF-8"?>
<Error><Code>InvalidRequest</Code><Message>Invalid browser POST multipart form</Message></Error>"#;
const MISSING_CONTENT_LENGTH_BODY: &[u8] = br#"<?xml version="1.0" encoding="UTF-8"?>
<Error><Code>MissingContentLength</Code><Message>Browser POST requires Content-Length</Message></Error>"#;
const SIGNED_AWS_CHUNKED_UNSUPPORTED_BODY: &[u8] = br#"<?xml version="1.0" encoding="UTF-8"?>
<Error><Code>NotImplemented</Code><Message>Signed aws-chunked payloads require per-chunk re-signing</Message></Error>"#;

pub(crate) struct OssProxy {
    backend: Backend,
    routes: BackendTable,
    credentials: Arc<dyn CredentialProvider>,
    metrics: Arc<RequestMetrics>,
    admission: AdmissionController,
    policy: RequestPolicy,
}

#[derive(Clone, Copy)]
struct RequestPolicy {
    downstream: DownstreamSettings,
    maximum_request_header_bytes: usize,
    maximum_post_form_metadata_bytes: usize,
    minimum_credential_validity: std::time::Duration,
}

enum BrowserPostPreparation {
    NotApplicable,
    Prepared {
        rewriter: BrowserPostRewriter,
        content_length: u64,
    },
    Rejected,
}

impl OssProxy {
    pub(crate) fn new(
        backend: Backend,
        routes: BackendTable,
        credentials: Arc<dyn CredentialProvider>,
        metrics: Arc<RequestMetrics>,
        admission: AdmissionController,
        settings: ProxySettings,
    ) -> Self {
        Self {
            backend,
            routes,
            credentials,
            metrics,
            admission,
            policy: RequestPolicy {
                downstream: settings.downstream,
                maximum_request_header_bytes: settings.resources.maximum_request_header_bytes,
                maximum_post_form_metadata_bytes: settings
                    .resources
                    .maximum_post_form_metadata_bytes,
                minimum_credential_validity: settings.minimum_credential_validity,
            },
        }
    }

    async fn respond_static(
        session: &mut Session,
        ctx: &mut RequestContext,
        status: u16,
        body: &'static [u8],
        retry_after: bool,
    ) -> Result<()> {
        // A rejected request may still have an unread multi-gigabyte body. Reusing
        // that downstream connection would require draining it, which defeats load
        // shedding and can desynchronize the next request.
        session.set_keepalive(None);
        let capacity = if retry_after { 3 } else { 2 };
        let mut response = ResponseHeader::build(status, Some(capacity))?;
        response.insert_header("content-type", "application/xml")?;
        response.insert_header("content-length", body.len().to_string())?;
        if retry_after {
            response.insert_header("retry-after", "1")?;
        }
        session
            .write_response_header(Box::new(response), false)
            .await?;
        session
            .write_response_body(Some(Bytes::from_static(body)), true)
            .await?;
        ctx.status = Some(status);
        ctx.response_bytes = body.len() as u64;
        Ok(())
    }

    async fn respond_unavailable(session: &mut Session, ctx: &mut RequestContext) -> Result<()> {
        Self::respond_static(session, ctx, 503, UNAVAILABLE_BODY, true).await
    }

    async fn prepare_browser_post_request(
        &self,
        session: &mut Session,
        ctx: &mut RequestContext,
    ) -> Result<BrowserPostPreparation> {
        let request = session.req_header();
        if !is_browser_form_post(request) {
            return Ok(BrowserPostPreparation::NotApplicable);
        }
        let content_type = request
            .headers
            .get(http::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .expect("browser form classification requires a valid content type")
            .to_owned();
        let Some(content_length) = request_content_length(request) else {
            Self::respond_static(session, ctx, 411, MISSING_CONTENT_LENGTH_BODY, false).await?;
            return Ok(BrowserPostPreparation::Rejected);
        };
        let Ok(rewriter) = BrowserPostRewriter::from_content_type(
            &content_type,
            self.policy.maximum_post_form_metadata_bytes,
        ) else {
            Self::respond_static(session, ctx, 400, INVALID_BROWSER_POST_BODY, false).await?;
            return Ok(BrowserPostPreparation::Rejected);
        };
        Ok(BrowserPostPreparation::Prepared {
            rewriter,
            content_length,
        })
    }

    async fn prepare_browser_post_body(
        &self,
        session: &mut Session,
        ctx: &mut RequestContext,
        mut rewriter: BrowserPostRewriter,
        original_content_length: u64,
        credentials: &ossproxy_core::SigningCredentials,
    ) -> Result<bool> {
        let mut consumed = 0_u64;
        let prepared = loop {
            let chunk = session.downstream_session.read_body_or_idle(false).await?;
            let Some(chunk) = chunk else {
                Self::respond_static(session, ctx, 400, INVALID_BROWSER_POST_BODY, false).await?;
                return Ok(true);
            };
            consumed = consumed
                .checked_add(chunk.len() as u64)
                .ok_or_else(|| Error::new(ErrorType::HTTPStatus(400)))?;
            let end_of_stream = session.downstream_session.is_body_done();
            match rewriter.process_chunk(
                &chunk,
                end_of_stream,
                self.backend.region(),
                credentials,
                SystemTime::now(),
            ) {
                Ok(BodyAction::Buffered) => {}
                Ok(BodyAction::Replace(prepared)) => break prepared,
                Err(_) => {
                    Self::respond_static(session, ctx, 400, INVALID_BROWSER_POST_BODY, false)
                        .await?;
                    return Ok(true);
                }
            }
        };
        let rewritten_content_length = original_content_length
            .checked_sub(consumed)
            .and_then(|remaining| remaining.checked_add(prepared.len() as u64))
            .ok_or_else(|| Error::new(ErrorType::HTTPStatus(400)))?;
        let prepared_len = prepared.len() as u64;
        let request = session.downstream_session.req_header_mut();
        request.remove_header(&http::header::TRANSFER_ENCODING);
        request.insert_header(
            http::header::CONTENT_LENGTH,
            rewritten_content_length.to_string(),
        )?;
        if !session.downstream_session.seed_retry_buffer(prepared) {
            return Err(Error::new(ErrorType::InternalError));
        }
        ctx.request_bytes = consumed;
        ctx.replayed_request_bytes = prepared_len;
        ctx.browser_post = true;
        Ok(false)
    }
}

#[async_trait]
impl ProxyHttp for OssProxy {
    type CTX = RequestContext;

    fn new_ctx(&self) -> Self::CTX {
        RequestContext::default()
    }

    async fn request_filter(&self, session: &mut Session, ctx: &mut Self::CTX) -> Result<bool> {
        session.set_read_timeout(Some(self.policy.downstream.read_timeout));
        session.set_write_timeout(Some(self.policy.downstream.write_timeout));
        session.set_keepalive(Some(self.policy.downstream.keepalive_timeout.as_secs()));

        let request = session.req_header();
        ctx.operation =
            classify_operation_with_headers(&request.method, &request.uri, &request.headers);
        if request_header_bytes(request) > self.policy.maximum_request_header_bytes {
            self.admission.record_header_rejection();
            Self::respond_static(session, ctx, 431, HEADER_TOO_LARGE_BODY, false).await?;
            return Ok(true);
        }
        if has_signed_aws_chunked_payload(request) {
            Self::respond_static(
                session,
                ctx,
                501,
                SIGNED_AWS_CHUNKED_UNSUPPORTED_BODY,
                false,
            )
            .await?;
            return Ok(true);
        }
        let post_form = match self.prepare_browser_post_request(session, ctx).await? {
            BrowserPostPreparation::NotApplicable => None,
            BrowserPostPreparation::Prepared {
                rewriter,
                content_length,
            } => Some((rewriter, content_length)),
            BrowserPostPreparation::Rejected => return Ok(true),
        };

        let Ok(permit) = self.admission.try_acquire_request() else {
            Self::respond_static(session, ctx, 503, OVERLOADED_BODY, true).await?;
            return Ok(true);
        };
        ctx.admission = Some(permit);

        let now = SystemTime::now();
        let route = self.routes.snapshot();
        let credentials = self
            .credentials
            .snapshot(now, self.policy.minimum_credential_validity)
            .ok();
        let (Some(route), Some(credentials)) = (route, credentials) else {
            Self::respond_unavailable(session, ctx).await?;
            return Ok(true);
        };
        ctx.backend = Some(route);
        ctx.credentials = Some(Arc::clone(&credentials));
        if let Some((rewriter, original_content_length)) = post_form
            && self
                .prepare_browser_post_body(
                    session,
                    ctx,
                    rewriter,
                    original_content_length,
                    &credentials,
                )
                .await?
        {
            return Ok(true);
        }
        Ok(false)
    }

    async fn upstream_peer(
        &self,
        _session: &mut Session,
        ctx: &mut Self::CTX,
    ) -> Result<Box<HttpPeer>> {
        ctx.backend
            .as_ref()
            .map(|backend| Box::new(backend.next_peer()))
            .ok_or_else(|| Error::new(ErrorType::InternalError))
    }

    async fn upstream_request_filter(
        &self,
        _session: &mut Session,
        upstream_request: &mut RequestHeader,
        ctx: &mut Self::CTX,
    ) -> Result<()> {
        let backend = ctx
            .backend
            .as_ref()
            .ok_or_else(|| Error::new(ErrorType::InternalError))?;
        let credentials = ctx
            .credentials
            .as_ref()
            .ok_or_else(|| Error::new(ErrorType::InternalError))?;
        let now = SystemTime::now();
        if !credentials.is_usable_at(now, std::time::Duration::ZERO) {
            return Err(Error::new(ErrorType::HTTPStatus(503)));
        }

        if let Some(uri) = strip_inbound_query_auth(&upstream_request.uri).map_err(|error| {
            Error::because(
                ErrorType::HTTPStatus(400),
                "cannot remove inbound query authentication",
                error,
            )
        })? {
            upstream_request.set_uri(uri);
        }
        upstream_request.insert_header("host", backend.host_header.clone())?;
        if ctx.browser_post {
            for name in [
                "authorization",
                "x-amz-date",
                "x-amz-security-token",
                "x-amz-content-sha256",
                "transfer-encoding",
            ] {
                upstream_request.remove_header(name);
            }
            return Ok(());
        }
        let signed_headers = s3_signing_headers(
            &upstream_request.method,
            &upstream_request.uri,
            &upstream_request.headers,
            self.backend.region(),
            credentials,
            now,
        )
        .map_err(|error| {
            Error::because(
                ErrorType::HTTPStatus(400),
                "cannot re-sign S3 request",
                error,
            )
        })?;
        for name in ["authorization", "x-amz-date", "x-amz-security-token"] {
            upstream_request.remove_header(name);
        }
        for (name, value) in signed_headers {
            upstream_request.insert_header(name, value)?;
        }
        Ok(())
    }

    async fn request_body_filter(
        &self,
        _session: &mut Session,
        body: &mut Option<Bytes>,
        _end_of_stream: bool,
        ctx: &mut Self::CTX,
    ) -> Result<()> {
        if let Some(chunk) = body.as_ref() {
            let replayed = ctx.replayed_request_bytes.min(chunk.len() as u64);
            ctx.replayed_request_bytes -= replayed;
            ctx.request_bytes = ctx
                .request_bytes
                .saturating_add((chunk.len() as u64).saturating_sub(replayed));
        }
        Ok(())
    }

    async fn response_filter(
        &self,
        _session: &mut Session,
        backend_response: &mut ResponseHeader,
        ctx: &mut Self::CTX,
    ) -> Result<()> {
        ctx.status = Some(backend_response.status.as_u16());
        Ok(())
    }

    fn response_body_filter(
        &self,
        _session: &mut Session,
        body: &mut Option<Bytes>,
        _end_of_stream: bool,
        ctx: &mut Self::CTX,
    ) -> Result<Option<std::time::Duration>> {
        if let Some(chunk) = body {
            ctx.response_bytes = ctx.response_bytes.saturating_add(chunk.len() as u64);
        }
        Ok(None)
    }

    async fn logging(
        &self,
        _session: &mut Session,
        error: Option<&pingora::prelude::Error>,
        ctx: &mut Self::CTX,
    ) {
        let latency_micros =
            u64::try_from(ctx.started_at.elapsed().as_micros()).unwrap_or(u64::MAX);
        let failed = error.is_some() || ctx.status.is_none_or(|status| status >= 400);
        self.metrics.record(RequestRecord {
            operation: ctx.operation,
            request_bytes: ctx.request_bytes,
            response_bytes: ctx.response_bytes,
            latency_micros,
            failed,
        });
        tracing::debug!(
            operation = ctx.operation.as_str(),
            status = ctx.status,
            request_bytes = ctx.request_bytes,
            response_bytes = ctx.response_bytes,
            latency_micros,
            failed,
            "S3 request completed"
        );
    }
}

fn request_header_bytes(request: &RequestHeader) -> usize {
    let uri_bytes = request
        .uri
        .path_and_query()
        .map_or(0, |path| path.as_str().len())
        .saturating_add(
            request
                .uri
                .scheme_str()
                .map_or(0, |scheme| scheme.len().saturating_add(3)),
        )
        .saturating_add(
            request
                .uri
                .authority()
                .map_or(0, |authority| authority.as_str().len()),
        );
    let request_line = request
        .method
        .as_str()
        .len()
        .saturating_add(uri_bytes)
        .saturating_add(16);
    request
        .headers
        .iter()
        .fold(request_line, |total, (name, value)| {
            total
                .saturating_add(name.as_str().len())
                .saturating_add(value.as_bytes().len())
                .saturating_add(4)
        })
}

fn request_content_length(request: &RequestHeader) -> Option<u64> {
    if request
        .headers
        .contains_key(http::header::TRANSFER_ENCODING)
    {
        return None;
    }
    let mut values = request.headers.get_all(http::header::CONTENT_LENGTH).iter();
    let value = values.next()?;
    if values.next().is_some() {
        return None;
    }
    value.to_str().ok()?.parse().ok()
}

fn is_browser_form_post(request: &RequestHeader) -> bool {
    request.method == http::Method::POST
        && request.uri.query().is_none()
        && request
            .headers
            .get(http::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| {
                value
                    .split_once(';')
                    .map_or(value, |(media_type, _)| media_type)
                    .trim()
                    .eq_ignore_ascii_case("multipart/form-data")
            })
}

fn has_signed_aws_chunked_payload(request: &RequestHeader) -> bool {
    request
        .headers
        .get_all("x-amz-content-sha256")
        .iter()
        .any(|header| {
            let value = header.as_bytes();
            matches!(
                value,
                b"STREAMING-AWS4-HMAC-SHA256-PAYLOAD"
                    | b"STREAMING-AWS4-HMAC-SHA256-PAYLOAD-TRAILER"
                    | b"STREAMING-AWS4-ECDSA-P256-SHA256-PAYLOAD"
                    | b"STREAMING-AWS4-ECDSA-P256-SHA256-PAYLOAD-TRAILER"
            )
        })
}

fn strip_inbound_query_auth(uri: &http::Uri) -> Result<Option<http::Uri>, http::uri::InvalidUri> {
    let Some(query) = uri.query() else {
        return Ok(None);
    };
    let has_sigv4 = query
        .split('&')
        .map(query_key)
        .any(|key| matches_ascii_case(key, &["x-amz-algorithm", "x-amz-signature"]));
    let has_sigv2_access = query
        .split('&')
        .map(query_key)
        .any(|key| key.eq_ignore_ascii_case("AWSAccessKeyId"));
    let has_sigv2_signature = query
        .split('&')
        .map(query_key)
        .any(|key| key.eq_ignore_ascii_case("Signature"));
    let has_sigv2 = has_sigv2_access && has_sigv2_signature;
    if !has_sigv4 && !has_sigv2 {
        return Ok(None);
    }

    let mut cleaned = String::with_capacity(uri.path().len() + query.len() + 1);
    cleaned.push_str(uri.path());
    let mut separator = '?';
    for pair in query.split('&') {
        let key = query_key(pair);
        let remove =
            (has_sigv4 && is_sigv4_query_auth(key)) || (has_sigv2 && is_sigv2_query_auth(key));
        if !remove {
            cleaned.push(separator);
            cleaned.push_str(pair);
            separator = '&';
        }
    }
    cleaned.parse().map(Some)
}

fn query_key(pair: &str) -> &str {
    pair.split_once('=').map_or(pair, |(key, _)| key)
}

fn matches_ascii_case(value: &str, expected: &[&str]) -> bool {
    expected
        .iter()
        .any(|candidate| value.eq_ignore_ascii_case(candidate))
}

fn is_sigv4_query_auth(key: &str) -> bool {
    matches_ascii_case(
        key,
        &[
            "x-amz-algorithm",
            "x-amz-credential",
            "x-amz-date",
            "x-amz-expires",
            "x-amz-signedheaders",
            "x-amz-signature",
            "x-amz-security-token",
            "x-amz-content-sha256",
        ],
    )
}

fn is_sigv2_query_auth(key: &str) -> bool {
    matches_ascii_case(key, &["AWSAccessKeyId", "Signature", "Expires"])
}

#[cfg(test)]
mod tests {
    use http::HeaderValue;
    use pingora::http::RequestHeader;

    use super::{has_signed_aws_chunked_payload, is_browser_form_post, strip_inbound_query_auth};

    #[test]
    fn removes_presigned_auth_and_preserves_s3_query() {
        let uri = "/bucket/key?versionId=3&X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=client&X-Amz-Signature=old&response-content-type=text%2Fplain"
            .parse()
            .expect("valid URI");

        let cleaned = strip_inbound_query_auth(&uri)
            .expect("query can be rebuilt")
            .expect("presigned auth is present");

        assert_eq!(
            cleaned,
            "/bucket/key?versionId=3&response-content-type=text%2Fplain"
        );
    }

    #[test]
    fn leaves_unsigned_query_byte_for_byte_unchanged() {
        let uri = "/bucket?prefix=a%2Fb&x-id=ListObjectsV2"
            .parse()
            .expect("valid URI");
        assert!(
            strip_inbound_query_auth(&uri)
                .expect("query is valid")
                .is_none()
        );
    }

    #[test]
    fn identifies_only_browser_policy_posts() {
        let mut browser_post =
            RequestHeader::build("POST", b"/bucket", Some(1)).expect("valid browser POST request");
        browser_post.headers.insert(
            http::header::CONTENT_TYPE,
            HeaderValue::from_static("multipart/form-data; boundary=example"),
        );
        assert!(is_browser_form_post(&browser_post));

        let multipart_complete =
            RequestHeader::build("POST", b"/bucket/key?uploadId=upload-1", Some(1))
                .expect("valid multipart completion request");
        assert!(!is_browser_form_post(&multipart_complete));
    }

    #[test]
    fn identifies_signed_but_not_unsigned_aws_chunked_payloads() {
        let mut request =
            RequestHeader::build("PUT", b"/bucket/key", Some(1)).expect("valid PUT request");
        request.headers.insert(
            "x-amz-content-sha256",
            HeaderValue::from_static("STREAMING-AWS4-HMAC-SHA256-PAYLOAD"),
        );
        assert!(has_signed_aws_chunked_payload(&request));

        request.headers.insert(
            "x-amz-content-sha256",
            HeaderValue::from_static("STREAMING-UNSIGNED-PAYLOAD-TRAILER"),
        );
        assert!(!has_signed_aws_chunked_payload(&request));
    }
}
