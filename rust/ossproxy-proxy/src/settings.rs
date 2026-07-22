use std::time::Duration;

#[derive(Clone, Copy, Debug)]
pub struct ResourceLimits {
    pub max_downstream_connections: usize,
    pub max_in_flight_requests: usize,
    pub maximum_request_header_bytes: usize,
    pub maximum_post_form_metadata_bytes: usize,
}

impl Default for ResourceLimits {
    fn default() -> Self {
        Self {
            max_downstream_connections: 64,
            max_in_flight_requests: 32,
            maximum_request_header_bytes: 64 * 1024,
            maximum_post_form_metadata_bytes: 64 * 1024,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct DownstreamSettings {
    pub read_timeout: Duration,
    pub write_timeout: Duration,
    pub keepalive_timeout: Duration,
    pub keepalive_request_limit: u32,
}

impl Default for DownstreamSettings {
    fn default() -> Self {
        Self {
            read_timeout: Duration::from_mins(1),
            write_timeout: Duration::from_mins(1),
            keepalive_timeout: Duration::from_secs(30),
            keepalive_request_limit: 1_000,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct BackendTransportSettings {
    pub dns_refresh_interval: Duration,
    pub dns_retry_interval: Duration,
    pub dns_lookup_timeout: Duration,
    pub connect_timeout: Duration,
    pub total_connect_timeout: Duration,
    pub read_timeout: Duration,
    pub write_timeout: Duration,
    pub idle_timeout: Duration,
}

impl Default for BackendTransportSettings {
    fn default() -> Self {
        Self {
            dns_refresh_interval: Duration::from_secs(30),
            dns_retry_interval: Duration::from_secs(1),
            dns_lookup_timeout: Duration::from_secs(3),
            connect_timeout: Duration::from_secs(3),
            total_connect_timeout: Duration::from_secs(5),
            read_timeout: Duration::from_mins(1),
            write_timeout: Duration::from_mins(1),
            idle_timeout: Duration::from_secs(90),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ProxySettings {
    pub resources: ResourceLimits,
    pub downstream: DownstreamSettings,
    pub backend_transport: BackendTransportSettings,
    pub minimum_credential_validity: Duration,
}

impl Default for ProxySettings {
    fn default() -> Self {
        Self {
            resources: ResourceLimits::default(),
            downstream: DownstreamSettings::default(),
            backend_transport: BackendTransportSettings::default(),
            minimum_credential_validity: Duration::from_secs(30),
        }
    }
}

impl ProxySettings {
    pub(crate) fn validate(&self) -> Result<(), crate::service::ProxyConfigError> {
        for (name, limit) in [
            (
                "resources.max_downstream_connections",
                self.resources.max_downstream_connections,
            ),
            (
                "resources.max_in_flight_requests",
                self.resources.max_in_flight_requests,
            ),
            (
                "resources.maximum_request_header_bytes",
                self.resources.maximum_request_header_bytes,
            ),
            (
                "resources.maximum_post_form_metadata_bytes",
                self.resources.maximum_post_form_metadata_bytes,
            ),
        ] {
            if limit == 0 {
                return Err(crate::service::ProxyConfigError::ZeroLimit(name));
            }
        }
        if self.resources.max_downstream_connections < self.resources.max_in_flight_requests {
            return Err(
                crate::service::ProxyConfigError::ConnectionLimitBelowRequestLimit {
                    connections: self.resources.max_downstream_connections,
                    requests: self.resources.max_in_flight_requests,
                },
            );
        }
        if self.downstream.keepalive_request_limit == 0 {
            return Err(crate::service::ProxyConfigError::ZeroLimit(
                "downstream.keepalive_request_limit",
            ));
        }
        for (name, duration) in [
            ("downstream.read_timeout", self.downstream.read_timeout),
            ("downstream.write_timeout", self.downstream.write_timeout),
            (
                "downstream.keepalive_timeout",
                self.downstream.keepalive_timeout,
            ),
            (
                "backend_transport.dns_refresh_interval",
                self.backend_transport.dns_refresh_interval,
            ),
            (
                "backend_transport.dns_retry_interval",
                self.backend_transport.dns_retry_interval,
            ),
            (
                "backend_transport.dns_lookup_timeout",
                self.backend_transport.dns_lookup_timeout,
            ),
            (
                "backend_transport.connect_timeout",
                self.backend_transport.connect_timeout,
            ),
            (
                "backend_transport.total_connect_timeout",
                self.backend_transport.total_connect_timeout,
            ),
            (
                "backend_transport.read_timeout",
                self.backend_transport.read_timeout,
            ),
            (
                "backend_transport.write_timeout",
                self.backend_transport.write_timeout,
            ),
            (
                "backend_transport.idle_timeout",
                self.backend_transport.idle_timeout,
            ),
        ] {
            if duration.is_zero() {
                return Err(crate::service::ProxyConfigError::ZeroDuration(name));
            }
        }
        if self.backend_transport.total_connect_timeout < self.backend_transport.connect_timeout {
            return Err(
                crate::service::ProxyConfigError::TotalConnectTimeoutBelowConnectTimeout {
                    connect_timeout: self.backend_transport.connect_timeout,
                    total_connect_timeout: self.backend_transport.total_connect_timeout,
                },
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::ProxySettings;

    #[test]
    fn connection_limit_must_cover_request_limit() {
        let mut settings = ProxySettings::default();
        settings.resources.max_downstream_connections = 3;
        settings.resources.max_in_flight_requests = 4;

        let error = settings
            .validate()
            .expect_err("invalid resource ordering must fail startup");
        assert!(matches!(
            error,
            crate::ProxyConfigError::ConnectionLimitBelowRequestLimit {
                connections: 3,
                requests: 4
            }
        ));
    }

    #[test]
    fn total_connect_timeout_must_cover_each_connection_attempt() {
        let mut settings = ProxySettings::default();
        settings.backend_transport.connect_timeout = std::time::Duration::from_secs(2);
        settings.backend_transport.total_connect_timeout = std::time::Duration::from_secs(1);

        let error = settings
            .validate()
            .expect_err("contradictory connect timeouts must fail startup");
        assert!(matches!(
            error,
            crate::ProxyConfigError::TotalConnectTimeoutBelowConnectTimeout { .. }
        ));
    }
}
