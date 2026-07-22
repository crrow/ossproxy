//! Production Pingora/Tokio data plane for `OSSProxy`.

mod admin;
mod admission;
mod backend;
mod context;
mod downstream;
mod post_form;
mod proxy;
mod service;
mod settings;

pub use service::{OssProxyService, ProxyConfigError};
pub use settings::{BackendTransportSettings, DownstreamSettings, ProxySettings, ResourceLimits};
