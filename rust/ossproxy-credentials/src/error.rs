use std::{sync::Arc, time::SystemTime};

#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    #[error("no credential generation has been published")]
    NotReady,
    #[error("credential generation {generation} expires too soon at {expires_at:?}")]
    InsufficientValidity {
        generation: Arc<str>,
        expires_at: Option<SystemTime>,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum PublishError {
    #[error("rotating provider accepts only expiring STS credentials")]
    NotTemporary,
    #[error("refusing to publish expired STS credentials")]
    Expired,
}

#[derive(Debug, thiserror::Error)]
pub enum StsProviderConfigError {
    #[error("STS provider duration {0} must be greater than zero")]
    ZeroDuration(&'static str),
    #[error("STS retry_initial must not exceed retry_maximum")]
    InvalidRetryRange,
}

#[derive(Debug, thiserror::Error)]
pub enum HttpStsClientConfigError {
    #[error("STS endpoint must be an absolute HTTP(S) URL")]
    InvalidEndpoint,
    #[error("STS endpoint must not contain embedded credentials")]
    EndpointCredentials,
    #[error("STS endpoint must not contain a query string or fragment")]
    EndpointQueryOrFragment,
    #[error("plaintext STS endpoints are allowed only on loopback unless explicitly enabled")]
    InsecureHttp,
    #[error("STS HTTP connect timeout must be greater than zero")]
    ZeroConnectTimeout,
    #[error("STS HTTP response limit must be greater than zero")]
    ZeroResponseLimit,
    #[error("failed to build the STS HTTP client")]
    ClientBuild,
    #[error("failed to read an STS TLS PEM file")]
    TlsFile(#[source] std::io::Error),
    #[error("STS TLS PEM file exceeds 1 MiB")]
    TlsFileTooLarge,
    #[error("STS additional CA certificate is invalid")]
    InvalidCaCertificate,
    #[error("STS client identity must contain a valid PEM certificate and private key")]
    InvalidClientIdentity,
}

#[derive(Debug, thiserror::Error)]
pub enum HttpStsClientError {
    #[error("STS control-plane request failed")]
    Transport(#[source] reqwest::Error),
    #[error("STS control-plane returned HTTP status {0}")]
    Status(u16),
    #[error("STS control-plane response exceeded the configured bound")]
    ResponseTooLarge,
    #[error("STS control-plane returned an invalid credential document")]
    InvalidResponse,
    #[error("STS control-plane returned an invalid credential expiry")]
    InvalidExpiry,
    #[error("failed to read the STS workload token file")]
    TokenFile(#[source] std::io::Error),
    #[error("STS workload token exceeds 16 KiB")]
    TokenTooLarge,
    #[error("STS workload token must be non-empty UTF-8")]
    InvalidToken,
    #[error("STS control-plane returned invalid credential fields")]
    Credentials(#[source] ossproxy_core::CredentialsError),
}
