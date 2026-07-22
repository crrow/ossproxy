use std::{env, net::SocketAddr, path::PathBuf, time::Duration};

use ossproxy_core::{Backend, SigningCredentials};
use ossproxy_credentials::{HttpStsClient, HttpStsClientSettings, StsProviderSettings};
use ossproxy_proxy::ProxySettings;
use thiserror::Error;

pub(crate) struct Config {
    pub(crate) data_listen: SocketAddr,
    pub(crate) admin_listen: SocketAddr,
    pub(crate) worker_threads: usize,
    pub(crate) upstream_keepalive_pool_size: usize,
    pub(crate) backend: Backend,
    pub(crate) credential_mode: CredentialMode,
    pub(crate) proxy: ProxySettings,
}

pub(crate) enum CredentialMode {
    StaticDev(SigningCredentials),
    StsHttp {
        client: HttpStsClient,
        settings: StsProviderSettings,
    },
}

impl Config {
    pub(crate) fn from_env() -> Result<Self, ConfigError> {
        let data_listen = loopback_address("OSSPROXY_LISTEN", "127.0.0.1:9001")?;
        let admin_listen = loopback_address("OSSPROXY_ADMIN_LISTEN", "127.0.0.1:9002")?;
        if data_listen == admin_listen {
            return Err(ConfigError::ConflictingListeners);
        }
        let worker_threads = positive_usize("OSSPROXY_WORKER_THREADS", 1)?;
        let upstream_keepalive_pool_size =
            positive_usize("OSSPROXY_UPSTREAM_KEEPALIVE_POOL_SIZE", 128)?;

        let backend = Backend::new(
            required("OSSPROXY_BACKEND_ENDPOINT")?
                .parse()
                .map_err(|source| ConfigError::InvalidUri {
                    name: "OSSPROXY_BACKEND_ENDPOINT",
                    source,
                })?,
            required("OSSPROXY_BACKEND_REGION")?,
        )?;
        let credential_mode = credential_mode_from_env()?;

        let mut proxy = ProxySettings::default();
        apply_resource_settings(&mut proxy)?;
        proxy.minimum_credential_validity = duration_seconds(
            "OSSPROXY_MIN_CREDENTIAL_VALIDITY_SECONDS",
            proxy.minimum_credential_validity,
        )?;
        proxy.downstream.read_timeout = duration_seconds(
            "OSSPROXY_DOWNSTREAM_READ_TIMEOUT_SECONDS",
            proxy.downstream.read_timeout,
        )?;
        proxy.downstream.write_timeout = duration_seconds(
            "OSSPROXY_DOWNSTREAM_WRITE_TIMEOUT_SECONDS",
            proxy.downstream.write_timeout,
        )?;
        proxy.downstream.keepalive_timeout = duration_seconds(
            "OSSPROXY_DOWNSTREAM_KEEPALIVE_SECONDS",
            proxy.downstream.keepalive_timeout,
        )?;
        proxy.downstream.keepalive_request_limit = positive_u32(
            "OSSPROXY_DOWNSTREAM_KEEPALIVE_REQUEST_LIMIT",
            proxy.downstream.keepalive_request_limit,
        )?;
        proxy.backend_transport.dns_refresh_interval = duration_seconds(
            "OSSPROXY_DNS_REFRESH_SECONDS",
            proxy.backend_transport.dns_refresh_interval,
        )?;
        proxy.backend_transport.dns_retry_interval = duration_seconds(
            "OSSPROXY_DNS_RETRY_SECONDS",
            proxy.backend_transport.dns_retry_interval,
        )?;
        proxy.backend_transport.dns_lookup_timeout = duration_millis(
            "OSSPROXY_DNS_LOOKUP_TIMEOUT_MILLIS",
            proxy.backend_transport.dns_lookup_timeout,
        )?;
        proxy.backend_transport.connect_timeout = duration_millis(
            "OSSPROXY_CONNECT_TIMEOUT_MILLIS",
            proxy.backend_transport.connect_timeout,
        )?;
        proxy.backend_transport.total_connect_timeout = duration_millis(
            "OSSPROXY_TOTAL_CONNECT_TIMEOUT_MILLIS",
            proxy.backend_transport.total_connect_timeout,
        )?;
        proxy.backend_transport.read_timeout = duration_seconds(
            "OSSPROXY_READ_TIMEOUT_SECONDS",
            proxy.backend_transport.read_timeout,
        )?;
        proxy.backend_transport.write_timeout = duration_seconds(
            "OSSPROXY_WRITE_TIMEOUT_SECONDS",
            proxy.backend_transport.write_timeout,
        )?;
        proxy.backend_transport.idle_timeout = duration_seconds(
            "OSSPROXY_IDLE_TIMEOUT_SECONDS",
            proxy.backend_transport.idle_timeout,
        )?;
        if let CredentialMode::StsHttp { settings, .. } = &credential_mode
            && settings.minimum_accepted_ttl < proxy.minimum_credential_validity
        {
            return Err(ConfigError::StsTtlBelowRequestGuard {
                accepted_ttl: settings.minimum_accepted_ttl,
                request_guard: proxy.minimum_credential_validity,
            });
        }

        Ok(Self {
            data_listen,
            admin_listen,
            worker_threads,
            upstream_keepalive_pool_size,
            backend,
            credential_mode,
            proxy,
        })
    }
}

fn apply_resource_settings(proxy: &mut ProxySettings) -> Result<(), ConfigError> {
    proxy.resources.max_downstream_connections = positive_usize(
        "OSSPROXY_MAX_DOWNSTREAM_CONNECTIONS",
        proxy.resources.max_downstream_connections,
    )?;
    proxy.resources.max_in_flight_requests = positive_usize(
        "OSSPROXY_MAX_IN_FLIGHT_REQUESTS",
        proxy.resources.max_in_flight_requests,
    )?;
    proxy.resources.maximum_request_header_bytes = positive_usize(
        "OSSPROXY_MAX_REQUEST_HEADER_BYTES",
        proxy.resources.maximum_request_header_bytes,
    )?;
    proxy.resources.maximum_post_form_metadata_bytes = positive_usize(
        "OSSPROXY_MAX_POST_FORM_METADATA_BYTES",
        proxy.resources.maximum_post_form_metadata_bytes,
    )?;
    Ok(())
}

fn credential_mode_from_env() -> Result<CredentialMode, ConfigError> {
    match required("OSSPROXY_CREDENTIAL_PROVIDER")?.as_str() {
        "static-dev" => Ok(CredentialMode::StaticDev(
            SigningCredentials::static_for_dev(
                required("OSSPROXY_STATIC_ACCESS_KEY_ID")?,
                required("OSSPROXY_STATIC_SECRET_ACCESS_KEY")?,
                env::var("OSSPROXY_STATIC_SESSION_TOKEN").ok(),
            )?,
        )),
        "sts-http" => {
            let defaults = StsProviderSettings::default();
            let settings = StsProviderSettings {
                request_timeout: duration_millis(
                    "OSSPROXY_STS_REQUEST_TIMEOUT_MILLIS",
                    defaults.request_timeout,
                )?,
                refresh_before: duration_seconds(
                    "OSSPROXY_STS_REFRESH_BEFORE_SECONDS",
                    defaults.refresh_before,
                )?,
                maximum_jitter: duration_seconds_allow_zero(
                    "OSSPROXY_STS_MAXIMUM_JITTER_SECONDS",
                    defaults.maximum_jitter,
                )?,
                retry_initial: duration_millis(
                    "OSSPROXY_STS_RETRY_INITIAL_MILLIS",
                    defaults.retry_initial,
                )?,
                retry_maximum: duration_millis(
                    "OSSPROXY_STS_RETRY_MAXIMUM_MILLIS",
                    defaults.retry_maximum,
                )?,
                minimum_accepted_ttl: duration_seconds(
                    "OSSPROXY_STS_MINIMUM_ACCEPTED_TTL_SECONDS",
                    defaults.minimum_accepted_ttl,
                )?,
            };
            let http_defaults = HttpStsClientSettings::default();
            let client = HttpStsClient::new(
                &required("OSSPROXY_STS_ENDPOINT")?,
                env::var("OSSPROXY_STS_BEARER_TOKEN_FILE")
                    .ok()
                    .filter(|value| !value.is_empty())
                    .map(PathBuf::from),
                &HttpStsClientSettings {
                    connect_timeout: duration_millis(
                        "OSSPROXY_STS_CONNECT_TIMEOUT_MILLIS",
                        http_defaults.connect_timeout,
                    )?,
                    maximum_response_bytes: positive_usize(
                        "OSSPROXY_STS_MAX_RESPONSE_BYTES",
                        http_defaults.maximum_response_bytes,
                    )?,
                    allow_insecure_http: boolean(
                        "OSSPROXY_STS_ALLOW_INSECURE_HTTP",
                        http_defaults.allow_insecure_http,
                    )?,
                    additional_ca_certificate_file: env::var("OSSPROXY_STS_CA_CERTIFICATE_FILE")
                        .ok()
                        .filter(|value| !value.is_empty())
                        .map(PathBuf::from),
                    client_identity_file: env::var("OSSPROXY_STS_CLIENT_IDENTITY_FILE")
                        .ok()
                        .filter(|value| !value.is_empty())
                        .map(PathBuf::from),
                },
            )?;
            Ok(CredentialMode::StsHttp { client, settings })
        }
        unsupported => Err(ConfigError::UnsupportedCredentialProvider(
            unsupported.to_owned(),
        )),
    }
}

fn positive_usize(name: &'static str, default: usize) -> Result<usize, ConfigError> {
    let value = env::var(name).map_or(Ok(default), |raw| {
        raw.parse::<usize>()
            .map_err(|source| ConfigError::InvalidInteger { name, source })
    })?;
    if value == 0 {
        return Err(ConfigError::ZeroInteger(name));
    }
    Ok(value)
}

fn positive_u32(name: &'static str, default: u32) -> Result<u32, ConfigError> {
    let value = env::var(name).map_or(Ok(default), |raw| {
        raw.parse::<u32>()
            .map_err(|source| ConfigError::InvalidU32 { name, source })
    })?;
    if value == 0 {
        return Err(ConfigError::ZeroInteger(name));
    }
    Ok(value)
}

fn required(name: &'static str) -> Result<String, ConfigError> {
    env::var(name).map_err(|_| ConfigError::Missing(name))
}

fn loopback_address(name: &'static str, default: &str) -> Result<SocketAddr, ConfigError> {
    let value = env::var(name).unwrap_or_else(|_| default.to_owned());
    let address = value
        .parse::<SocketAddr>()
        .map_err(|source| ConfigError::InvalidAddress { name, source })?;
    if !address.ip().is_loopback() {
        return Err(ConfigError::NonLoopbackAddress { name, address });
    }
    Ok(address)
}

fn duration_seconds(name: &'static str, default: Duration) -> Result<Duration, ConfigError> {
    duration(name, default.as_secs(), Duration::from_secs)
}

fn duration_seconds_allow_zero(
    name: &'static str,
    default: Duration,
) -> Result<Duration, ConfigError> {
    let value = env::var(name).map_or(Ok(default.as_secs()), |raw| {
        raw.parse::<u64>()
            .map_err(|source| ConfigError::InvalidInteger { name, source })
    })?;
    Ok(Duration::from_secs(value))
}

fn duration_millis(name: &'static str, default: Duration) -> Result<Duration, ConfigError> {
    let default = u64::try_from(default.as_millis()).unwrap_or(u64::MAX);
    duration(name, default, Duration::from_millis)
}

fn duration(
    name: &'static str,
    default: u64,
    unit: fn(u64) -> Duration,
) -> Result<Duration, ConfigError> {
    let value = env::var(name).map_or(Ok(default), |raw| {
        raw.parse::<u64>()
            .map_err(|source| ConfigError::InvalidInteger { name, source })
    })?;
    if value == 0 {
        return Err(ConfigError::ZeroDuration(name));
    }
    Ok(unit(value))
}

fn boolean(name: &'static str, default: bool) -> Result<bool, ConfigError> {
    env::var(name).map_or(Ok(default), |raw| match raw.to_ascii_lowercase().as_str() {
        "true" | "1" => Ok(true),
        "false" | "0" => Ok(false),
        _ => Err(ConfigError::InvalidBoolean(name)),
    })
}

#[derive(Debug, Error)]
pub(crate) enum ConfigError {
    #[error("required environment variable {0} is missing")]
    Missing(&'static str),
    #[error("{name} is not a socket address")]
    InvalidAddress {
        name: &'static str,
        #[source]
        source: std::net::AddrParseError,
    },
    #[error("{name} must be loopback for sidecar isolation, got {address}")]
    NonLoopbackAddress {
        name: &'static str,
        address: SocketAddr,
    },
    #[error("data and admin listeners must use different addresses")]
    ConflictingListeners,
    #[error("{name} is not a valid URI")]
    InvalidUri {
        name: &'static str,
        #[source]
        source: http::uri::InvalidUri,
    },
    #[error(transparent)]
    Backend(#[from] ossproxy_core::BackendError),
    #[error(transparent)]
    Credentials(#[from] ossproxy_core::CredentialsError),
    #[error(transparent)]
    HttpStsClient(#[from] ossproxy_credentials::HttpStsClientConfigError),
    #[error("unsupported CredentialProvider {0}; expected sts-http or static-dev")]
    UnsupportedCredentialProvider(String),
    #[error("{name} must be an integer")]
    InvalidInteger {
        name: &'static str,
        #[source]
        source: std::num::ParseIntError,
    },
    #[error("{name} must be an unsigned 32-bit integer")]
    InvalidU32 {
        name: &'static str,
        #[source]
        source: std::num::ParseIntError,
    },
    #[error("{0} must be true, false, 1, or 0")]
    InvalidBoolean(&'static str),
    #[error("{0} must be greater than zero")]
    ZeroDuration(&'static str),
    #[error("{0} must be greater than zero")]
    ZeroInteger(&'static str),
    #[error(
        "STS minimum accepted TTL ({accepted_ttl:?}) must cover the request credential guard ({request_guard:?})"
    )]
    StsTtlBelowRequestGuard {
        accepted_ttl: Duration,
        request_guard: Duration,
    },
}
