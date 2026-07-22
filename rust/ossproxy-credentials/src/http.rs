use std::{
    io::Read,
    path::PathBuf,
    time::{Duration, SystemTime},
};

use async_trait::async_trait;
use ossproxy_core::SigningCredentials;
use reqwest::{Url, redirect::Policy};
use serde::Deserialize;
use tokio::io::AsyncReadExt;

use crate::{BoxError, HttpStsClientConfigError, HttpStsClientError, StsClient};

const MAXIMUM_BEARER_TOKEN_BYTES: usize = 16 * 1024;
const MAXIMUM_TLS_PEM_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Debug)]
pub struct HttpStsClientSettings {
    pub connect_timeout: Duration,
    pub maximum_response_bytes: usize,
    pub allow_insecure_http: bool,
    pub additional_ca_certificate_file: Option<PathBuf>,
    pub client_identity_file: Option<PathBuf>,
}

impl Default for HttpStsClientSettings {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(3),
            maximum_response_bytes: 64 * 1024,
            allow_insecure_http: false,
            additional_ca_certificate_file: None,
            client_identity_file: None,
        }
    }
}

/// Bounded HTTP client for the central api-server's STS credential endpoint.
///
/// The endpoint accepts an empty `POST` and returns a JSON object containing
/// `access_key_id`, `secret_access_key`, `session_token`,
/// `expires_at_unix_seconds`, and `generation`. An optional bearer token is read
/// afresh from a file for every exchange so projected workload tokens can rotate.
pub struct HttpStsClient {
    client: reqwest::Client,
    endpoint: Url,
    bearer_token_file: Option<PathBuf>,
    maximum_response_bytes: usize,
}

impl std::fmt::Debug for HttpStsClient {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HttpStsClient")
            .field("endpoint", &self.endpoint)
            .field("bearer_token_file", &self.bearer_token_file)
            .field("maximum_response_bytes", &self.maximum_response_bytes)
            .finish_non_exhaustive()
    }
}

impl HttpStsClient {
    /// Builds a hardened, non-redirecting control-plane client.
    ///
    /// # Errors
    ///
    /// Returns [`HttpStsClientConfigError`] for an invalid endpoint, an unsafe
    /// plaintext endpoint, a zero bound, or a TLS client construction failure.
    pub fn new(
        endpoint: &str,
        bearer_token_file: Option<PathBuf>,
        settings: &HttpStsClientSettings,
    ) -> Result<Self, HttpStsClientConfigError> {
        if settings.connect_timeout.is_zero() {
            return Err(HttpStsClientConfigError::ZeroConnectTimeout);
        }
        if settings.maximum_response_bytes == 0 {
            return Err(HttpStsClientConfigError::ZeroResponseLimit);
        }

        let endpoint =
            Url::parse(endpoint).map_err(|_| HttpStsClientConfigError::InvalidEndpoint)?;
        if !endpoint.username().is_empty() || endpoint.password().is_some() {
            return Err(HttpStsClientConfigError::EndpointCredentials);
        }
        if endpoint.query().is_some() || endpoint.fragment().is_some() {
            return Err(HttpStsClientConfigError::EndpointQueryOrFragment);
        }
        match endpoint.scheme() {
            "https" => {}
            "http" if settings.allow_insecure_http || endpoint_is_loopback(&endpoint) => {}
            "http" => return Err(HttpStsClientConfigError::InsecureHttp),
            _ => return Err(HttpStsClientConfigError::InvalidEndpoint),
        }

        let mut client = reqwest::Client::builder()
            .connect_timeout(settings.connect_timeout)
            .redirect(Policy::none())
            .no_proxy()
            .user_agent(concat!("ossproxy/", env!("CARGO_PKG_VERSION")));
        if let Some(path) = &settings.additional_ca_certificate_file {
            let pem = read_bounded_pem(path)?;
            let certificate = reqwest::Certificate::from_pem(&pem)
                .map_err(|_| HttpStsClientConfigError::InvalidCaCertificate)?;
            client = client.add_root_certificate(certificate);
        }
        if let Some(path) = &settings.client_identity_file {
            let pem = read_bounded_pem(path)?;
            let identity = reqwest::Identity::from_pem(&pem)
                .map_err(|_| HttpStsClientConfigError::InvalidClientIdentity)?;
            client = client.identity(identity);
        }
        let client = client
            .build()
            .map_err(|_| HttpStsClientConfigError::ClientBuild)?;
        Ok(Self {
            client,
            endpoint,
            bearer_token_file,
            maximum_response_bytes: settings.maximum_response_bytes,
        })
    }

    async fn bearer_token(&self) -> Result<Option<String>, HttpStsClientError> {
        let Some(path) = &self.bearer_token_file else {
            return Ok(None);
        };
        let metadata = tokio::fs::metadata(path)
            .await
            .map_err(HttpStsClientError::TokenFile)?;
        let maximum_bearer_token_bytes =
            u64::try_from(MAXIMUM_BEARER_TOKEN_BYTES).unwrap_or(u64::MAX);
        if metadata.len() > maximum_bearer_token_bytes {
            return Err(HttpStsClientError::TokenTooLarge);
        }

        let file = tokio::fs::File::open(path)
            .await
            .map_err(HttpStsClientError::TokenFile)?;
        let mut bytes = Vec::with_capacity(
            usize::try_from(metadata.len()).unwrap_or(MAXIMUM_BEARER_TOKEN_BYTES),
        );
        file.take(maximum_bearer_token_bytes.saturating_add(1))
            .read_to_end(&mut bytes)
            .await
            .map_err(HttpStsClientError::TokenFile)?;
        if bytes.len() > MAXIMUM_BEARER_TOKEN_BYTES {
            return Err(HttpStsClientError::TokenTooLarge);
        }
        let token = String::from_utf8(bytes).map_err(|_| HttpStsClientError::InvalidToken)?;
        let token = token.trim().to_owned();
        if token.is_empty() {
            return Err(HttpStsClientError::InvalidToken);
        }
        Ok(Some(token))
    }

    async fn response_body(
        &self,
        mut response: reqwest::Response,
    ) -> Result<Vec<u8>, HttpStsClientError> {
        if response
            .content_length()
            .is_some_and(|length| length > self.maximum_response_bytes as u64)
        {
            return Err(HttpStsClientError::ResponseTooLarge);
        }
        let mut body = Vec::with_capacity(
            response
                .content_length()
                .and_then(|length| usize::try_from(length).ok())
                .unwrap_or(0)
                .min(self.maximum_response_bytes),
        );
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(HttpStsClientError::Transport)?
        {
            if body
                .len()
                .checked_add(chunk.len())
                .is_none_or(|length| length > self.maximum_response_bytes)
            {
                return Err(HttpStsClientError::ResponseTooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }
}

#[async_trait]
impl StsClient for HttpStsClient {
    async fn acquire(&self) -> Result<SigningCredentials, BoxError> {
        let mut request = self
            .client
            .post(self.endpoint.clone())
            .header(reqwest::header::ACCEPT, "application/json")
            .header(reqwest::header::CONTENT_LENGTH, 0);
        if let Some(token) = self.bearer_token().await? {
            request = request.bearer_auth(token);
        }

        let response = request
            .send()
            .await
            .map_err(HttpStsClientError::Transport)?;
        let status = response.status();
        if !status.is_success() {
            return Err(Box::new(HttpStsClientError::Status(status.as_u16())));
        }
        let body = self.response_body(response).await?;
        let wire: CredentialResponse =
            serde_json::from_slice(&body).map_err(|_| HttpStsClientError::InvalidResponse)?;
        let expires_at = SystemTime::UNIX_EPOCH
            .checked_add(Duration::from_secs(wire.expires_at_unix_seconds))
            .ok_or(HttpStsClientError::InvalidExpiry)?;
        SigningCredentials::temporary(
            wire.access_key_id,
            wire.secret_access_key,
            wire.session_token,
            expires_at,
            wire.generation,
        )
        .map_err(|error| Box::new(HttpStsClientError::Credentials(error)) as BoxError)
    }
}

#[derive(Deserialize)]
struct CredentialResponse {
    access_key_id: String,
    secret_access_key: String,
    session_token: String,
    expires_at_unix_seconds: u64,
    generation: String,
}

fn endpoint_is_loopback(endpoint: &Url) -> bool {
    endpoint.host_str().is_some_and(|host| {
        host.eq_ignore_ascii_case("localhost")
            || host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|address| address.is_loopback())
    })
}

fn read_bounded_pem(path: &std::path::Path) -> Result<Vec<u8>, HttpStsClientConfigError> {
    let file = std::fs::File::open(path).map_err(HttpStsClientConfigError::TlsFile)?;
    let mut pem = Vec::new();
    file.take(MAXIMUM_TLS_PEM_BYTES.saturating_add(1))
        .read_to_end(&mut pem)
        .map_err(HttpStsClientConfigError::TlsFile)?;
    if pem.len() > usize::try_from(MAXIMUM_TLS_PEM_BYTES).unwrap_or(usize::MAX) {
        return Err(HttpStsClientConfigError::TlsFileTooLarge);
    }
    Ok(pem)
}
