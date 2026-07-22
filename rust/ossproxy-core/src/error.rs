#[derive(Debug, thiserror::Error)]
pub enum BackendError {
    #[error("backend endpoint must be an http(s) origin without credentials, query, or base path")]
    InvalidEndpoint,
    #[error("backend signing region cannot be empty")]
    EmptyRegion,
    #[error("backend signing region must contain only ASCII letters, digits, '-', '_', or '.'")]
    InvalidRegion,
}

#[derive(Debug, thiserror::Error)]
pub enum CredentialsError {
    #[error("credential field {0} cannot be empty")]
    EmptyField(&'static str),
}

#[derive(Debug, thiserror::Error)]
pub enum SigningError {
    #[error("request contains a non-text header")]
    NonTextHeader,
    #[error("request contains multiple x-amz-content-sha256 headers")]
    AmbiguousPayloadHash,
    #[error("payload signing mode is not stream-safe: {0}")]
    UnsupportedPayloadMode(String),
    #[error("S3 POST policy signing failed: {0}")]
    PostPolicy(String),
    #[error("SigV4 signing failed: {0}")]
    SigV4(String),
}
