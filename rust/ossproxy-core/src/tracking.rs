use std::sync::atomic::{AtomicU64, Ordering};

use http::{Method, Uri};

/// A bounded label set for the S3 operations that matter on the proxy hot path.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(usize)]
pub enum S3Operation {
    ListBuckets,
    CreateBucket,
    HeadBucket,
    DeleteBucket,
    GetObject,
    HeadObject,
    PutObject,
    PostObject,
    CopyObject,
    DeleteObject,
    ListObjects,
    DeleteObjects,
    CreateMultipartUpload,
    UploadPart,
    UploadPartCopy,
    ListParts,
    ListMultipartUploads,
    CompleteMultipartUpload,
    AbortMultipartUpload,
    GetBucketSubresource,
    PutBucketSubresource,
    DeleteBucketSubresource,
    GetObjectSubresource,
    PutObjectSubresource,
    DeleteObjectSubresource,
    PostObjectSubresource,
    Other,
}

impl S3Operation {
    pub const COUNT: usize = 27;
    pub const ALL: [Self; Self::COUNT] = [
        Self::ListBuckets,
        Self::CreateBucket,
        Self::HeadBucket,
        Self::DeleteBucket,
        Self::GetObject,
        Self::HeadObject,
        Self::PutObject,
        Self::PostObject,
        Self::CopyObject,
        Self::DeleteObject,
        Self::ListObjects,
        Self::DeleteObjects,
        Self::CreateMultipartUpload,
        Self::UploadPart,
        Self::UploadPartCopy,
        Self::ListParts,
        Self::ListMultipartUploads,
        Self::CompleteMultipartUpload,
        Self::AbortMultipartUpload,
        Self::GetBucketSubresource,
        Self::PutBucketSubresource,
        Self::DeleteBucketSubresource,
        Self::GetObjectSubresource,
        Self::PutObjectSubresource,
        Self::DeleteObjectSubresource,
        Self::PostObjectSubresource,
        Self::Other,
    ];

    #[must_use]
    pub const fn as_index(self) -> usize {
        self as usize
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ListBuckets => "list_buckets",
            Self::CreateBucket => "create_bucket",
            Self::HeadBucket => "head_bucket",
            Self::DeleteBucket => "delete_bucket",
            Self::GetObject => "get_object",
            Self::HeadObject => "head_object",
            Self::PutObject => "put_object",
            Self::PostObject => "post_object",
            Self::CopyObject => "copy_object",
            Self::DeleteObject => "delete_object",
            Self::ListObjects => "list_objects",
            Self::DeleteObjects => "delete_objects",
            Self::CreateMultipartUpload => "create_multipart_upload",
            Self::UploadPart => "upload_part",
            Self::UploadPartCopy => "upload_part_copy",
            Self::ListParts => "list_parts",
            Self::ListMultipartUploads => "list_multipart_uploads",
            Self::CompleteMultipartUpload => "complete_multipart_upload",
            Self::AbortMultipartUpload => "abort_multipart_upload",
            Self::GetBucketSubresource => "get_bucket_subresource",
            Self::PutBucketSubresource => "put_bucket_subresource",
            Self::DeleteBucketSubresource => "delete_bucket_subresource",
            Self::GetObjectSubresource => "get_object_subresource",
            Self::PutObjectSubresource => "put_object_subresource",
            Self::DeleteObjectSubresource => "delete_object_subresource",
            Self::PostObjectSubresource => "post_object_subresource",
            Self::Other => "other",
        }
    }
}

/// Classifies an S3 request using only method and query keys, without allocating.
#[must_use]
pub fn classify_operation(method: &Method, uri: &Uri) -> S3Operation {
    classify_operation_inner(method, uri, false)
}

/// Classifies an S3 request using method, resource shape, query subresources,
/// and the copy-source header, without allocating dynamic metric labels.
#[must_use]
pub fn classify_operation_with_headers(
    method: &Method,
    uri: &Uri,
    headers: &http::HeaderMap,
) -> S3Operation {
    classify_operation_inner(method, uri, headers.contains_key("x-amz-copy-source"))
}

fn classify_operation_inner(method: &Method, uri: &Uri, is_copy: bool) -> S3Operation {
    let query = uri.query().unwrap_or_default();
    let multipart = has_query_key(query, "uploadId");
    let path = uri.path().trim_matches('/');
    if path.is_empty() {
        return if *method == Method::GET {
            S3Operation::ListBuckets
        } else {
            S3Operation::Other
        };
    }

    let is_object = path.split_once('/').is_some_and(|(_, key)| !key.is_empty());
    if !is_object {
        return match *method {
            Method::GET if has_query_key(query, "uploads") => S3Operation::ListMultipartUploads,
            Method::GET if has_bucket_subresource(query) => S3Operation::GetBucketSubresource,
            Method::GET => S3Operation::ListObjects,
            Method::HEAD => S3Operation::HeadBucket,
            Method::PUT if has_bucket_subresource(query) => S3Operation::PutBucketSubresource,
            Method::PUT => S3Operation::CreateBucket,
            Method::DELETE if has_bucket_subresource(query) => S3Operation::DeleteBucketSubresource,
            Method::DELETE => S3Operation::DeleteBucket,
            Method::POST if has_query_key(query, "delete") => S3Operation::DeleteObjects,
            Method::POST => S3Operation::PostObject,
            _ => S3Operation::Other,
        };
    }

    match *method {
        Method::GET if multipart => S3Operation::ListParts,
        Method::GET if has_object_subresource(query) => S3Operation::GetObjectSubresource,
        Method::GET => S3Operation::GetObject,
        Method::HEAD => S3Operation::HeadObject,
        Method::PUT if multipart && has_query_key(query, "partNumber") && is_copy => {
            S3Operation::UploadPartCopy
        }
        Method::PUT if multipart && has_query_key(query, "partNumber") => S3Operation::UploadPart,
        Method::PUT if is_copy => S3Operation::CopyObject,
        Method::PUT if has_object_subresource(query) => S3Operation::PutObjectSubresource,
        Method::PUT => S3Operation::PutObject,
        Method::DELETE if multipart => S3Operation::AbortMultipartUpload,
        Method::DELETE if has_object_subresource(query) => S3Operation::DeleteObjectSubresource,
        Method::DELETE => S3Operation::DeleteObject,
        Method::POST if has_query_key(query, "uploads") => S3Operation::CreateMultipartUpload,
        Method::POST if multipart => S3Operation::CompleteMultipartUpload,
        Method::POST if has_object_subresource(query) => S3Operation::PostObjectSubresource,
        _ => S3Operation::Other,
    }
}

fn has_bucket_subresource(query: &str) -> bool {
    has_any_query_key(
        query,
        &[
            "accelerate",
            "acl",
            "analytics",
            "cors",
            "encryption",
            "intelligent-tiering",
            "inventory",
            "lifecycle",
            "location",
            "logging",
            "metadataConfiguration",
            "metadataTable",
            "metrics",
            "notification",
            "object-lock",
            "ownershipControls",
            "policy",
            "policyStatus",
            "publicAccessBlock",
            "replication",
            "requestPayment",
            "tagging",
            "versioning",
            "website",
        ],
    )
}

fn has_object_subresource(query: &str) -> bool {
    has_any_query_key(
        query,
        &[
            "acl",
            "attributes",
            "legal-hold",
            "restore",
            "retention",
            "select",
            "tagging",
            "torrent",
        ],
    )
}

fn has_any_query_key(query: &str, expected: &[&str]) -> bool {
    query.split('&').any(|pair| {
        let key = pair.split_once('=').map_or(pair, |(key, _)| key);
        expected.contains(&key)
    })
}

fn has_query_key(query: &str, expected: &str) -> bool {
    query.split('&').any(|pair| {
        pair.split_once('=')
            .map_or(pair == expected, |(key, _)| key == expected)
    })
}

#[derive(Clone, Copy, Debug)]
pub struct RequestRecord {
    pub operation: S3Operation,
    pub request_bytes: u64,
    pub response_bytes: u64,
    pub latency_micros: u64,
    pub failed: bool,
}

/// Low-contention counters suitable for per-request accounting.
pub struct RequestMetrics {
    operations: [AtomicU64; S3Operation::COUNT],
    requests: AtomicU64,
    failures: AtomicU64,
    request_bytes: AtomicU64,
    response_bytes: AtomicU64,
    latency_micros: AtomicU64,
}

impl Default for RequestMetrics {
    fn default() -> Self {
        Self {
            operations: std::array::from_fn(|_| AtomicU64::new(0)),
            requests: AtomicU64::new(0),
            failures: AtomicU64::new(0),
            request_bytes: AtomicU64::new(0),
            response_bytes: AtomicU64::new(0),
            latency_micros: AtomicU64::new(0),
        }
    }
}

impl RequestMetrics {
    pub fn record(&self, record: RequestRecord) {
        self.operations[record.operation.as_index()].fetch_add(1, Ordering::Relaxed);
        self.requests.fetch_add(1, Ordering::Relaxed);
        self.request_bytes
            .fetch_add(record.request_bytes, Ordering::Relaxed);
        self.response_bytes
            .fetch_add(record.response_bytes, Ordering::Relaxed);
        self.latency_micros
            .fetch_add(record.latency_micros, Ordering::Relaxed);
        if record.failed {
            self.failures.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[must_use]
    pub fn snapshot(&self) -> RequestMetricsSnapshot {
        RequestMetricsSnapshot {
            operations: std::array::from_fn(|index| self.operations[index].load(Ordering::Relaxed)),
            requests: self.requests.load(Ordering::Relaxed),
            failures: self.failures.load(Ordering::Relaxed),
            request_bytes: self.request_bytes.load(Ordering::Relaxed),
            response_bytes: self.response_bytes.load(Ordering::Relaxed),
            latency_micros: self.latency_micros.load(Ordering::Relaxed),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RequestMetricsSnapshot {
    pub operations: [u64; S3Operation::COUNT],
    pub requests: u64,
    pub failures: u64,
    pub request_bytes: u64,
    pub response_bytes: u64,
    pub latency_micros: u64,
}
