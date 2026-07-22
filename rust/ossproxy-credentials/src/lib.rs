//! `CredentialProvider` adapters for request-time credential snapshots.

mod error;
mod http;
mod provider;
mod rotating;
mod r#static;
mod sts;

pub use error::{
    HttpStsClientConfigError, HttpStsClientError, ProviderError, PublishError,
    StsProviderConfigError,
};
pub use http::{HttpStsClient, HttpStsClientSettings};
pub use provider::CredentialProvider;
pub use rotating::RotatingProvider;
pub use r#static::StaticProvider;
pub use sts::{BoxError, StsClient, StsProvider, StsProviderSettings};
