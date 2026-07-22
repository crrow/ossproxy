use std::sync::{
    Arc,
    atomic::{AtomicU64, AtomicUsize, Ordering},
};

use tokio::sync::{OwnedSemaphorePermit, Semaphore, TryAcquireError};

#[derive(Clone)]
pub(crate) struct AdmissionController {
    inner: Arc<AdmissionInner>,
}

struct AdmissionInner {
    connection_permits: Arc<Semaphore>,
    connection_limit: usize,
    connection_high_watermark: AtomicUsize,
    connection_rejections: AtomicU64,
    request_permits: Arc<Semaphore>,
    request_limit: usize,
    request_high_watermark: AtomicUsize,
    overload_rejections: AtomicU64,
    header_rejections: AtomicU64,
}

pub(crate) struct AdmissionPermit {
    _permit: OwnedSemaphorePermit,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct AdmissionSnapshot {
    pub(crate) connection_limit: usize,
    pub(crate) connections_active: usize,
    pub(crate) connection_high_watermark: usize,
    pub(crate) connection_rejections: u64,
    pub(crate) request_limit: usize,
    pub(crate) requests_active: usize,
    pub(crate) request_high_watermark: usize,
    pub(crate) overload_rejections: u64,
    pub(crate) header_rejections: u64,
}

impl AdmissionController {
    pub(crate) fn new(connection_limit: usize, request_limit: usize) -> Self {
        Self {
            inner: Arc::new(AdmissionInner {
                connection_permits: Arc::new(Semaphore::new(connection_limit)),
                connection_limit,
                connection_high_watermark: AtomicUsize::new(0),
                connection_rejections: AtomicU64::new(0),
                request_permits: Arc::new(Semaphore::new(request_limit)),
                request_limit,
                request_high_watermark: AtomicUsize::new(0),
                overload_rejections: AtomicU64::new(0),
                header_rejections: AtomicU64::new(0),
            }),
        }
    }

    pub(crate) fn try_acquire_connection(&self) -> Result<AdmissionPermit, TryAcquireError> {
        acquire(
            &self.inner.connection_permits,
            self.inner.connection_limit,
            &self.inner.connection_high_watermark,
            &self.inner.connection_rejections,
        )
    }

    pub(crate) fn try_acquire_request(&self) -> Result<AdmissionPermit, TryAcquireError> {
        acquire(
            &self.inner.request_permits,
            self.inner.request_limit,
            &self.inner.request_high_watermark,
            &self.inner.overload_rejections,
        )
    }

    pub(crate) fn record_header_rejection(&self) {
        self.inner.header_rejections.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn snapshot(&self) -> AdmissionSnapshot {
        AdmissionSnapshot {
            connection_limit: self.inner.connection_limit,
            connections_active: active(&self.inner.connection_permits, self.inner.connection_limit),
            connection_high_watermark: self.inner.connection_high_watermark.load(Ordering::Relaxed),
            connection_rejections: self.inner.connection_rejections.load(Ordering::Relaxed),
            request_limit: self.inner.request_limit,
            requests_active: active(&self.inner.request_permits, self.inner.request_limit),
            request_high_watermark: self.inner.request_high_watermark.load(Ordering::Relaxed),
            overload_rejections: self.inner.overload_rejections.load(Ordering::Relaxed),
            header_rejections: self.inner.header_rejections.load(Ordering::Relaxed),
        }
    }
}

fn acquire(
    permits: &Arc<Semaphore>,
    limit: usize,
    high_watermark: &AtomicUsize,
    rejections: &AtomicU64,
) -> Result<AdmissionPermit, TryAcquireError> {
    match Arc::clone(permits).try_acquire_owned() {
        Ok(permit) => {
            high_watermark.fetch_max(active(permits, limit), Ordering::Relaxed);
            Ok(AdmissionPermit { _permit: permit })
        }
        Err(error) => {
            rejections.fetch_add(1, Ordering::Relaxed);
            Err(error)
        }
    }
}

fn active(permits: &Semaphore, limit: usize) -> usize {
    limit.saturating_sub(permits.available_permits())
}

#[cfg(test)]
mod tests {
    use super::AdmissionController;

    #[test]
    fn rejects_requests_without_queueing_and_releases_via_raii() {
        let admission = AdmissionController::new(2, 1);
        let permit = admission
            .try_acquire_request()
            .expect("first request is admitted");
        assert!(admission.try_acquire_request().is_err());
        assert_eq!(admission.snapshot().requests_active, 1);
        assert_eq!(admission.snapshot().overload_rejections, 1);

        drop(permit);
        let _permit = admission
            .try_acquire_request()
            .expect("capacity is released on drop");
        assert_eq!(admission.snapshot().request_high_watermark, 1);
    }

    #[test]
    fn bounds_connections_before_http_parsing() {
        let admission = AdmissionController::new(1, 1);
        let _connection = admission
            .try_acquire_connection()
            .expect("first connection is admitted");
        assert!(admission.try_acquire_connection().is_err());
        assert_eq!(admission.snapshot().connections_active, 1);
        assert_eq!(admission.snapshot().connection_rejections, 1);
    }
}
