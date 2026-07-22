//! S3 backend, credentials, signing, classification, and tracking primitives.

mod backend;
mod credentials;
mod error;
mod signing;
mod tracking;

pub use backend::Backend;
pub use credentials::SigningCredentials;
pub use error::{BackendError, CredentialsError, SigningError};
pub use signing::{
    PostPolicyAuthentication, PostPolicySignatureVersion, s3_post_policy_authentication,
    s3_signing_headers, sign_s3_request,
};
pub use tracking::{
    RequestMetrics, RequestMetricsSnapshot, RequestRecord, S3Operation, classify_operation,
    classify_operation_with_headers,
};
