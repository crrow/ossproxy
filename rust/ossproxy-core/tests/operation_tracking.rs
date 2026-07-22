use http::{HeaderMap, HeaderValue, Method, Uri};
use ossproxy_core::{
    RequestMetrics, RequestRecord, S3Operation, classify_operation, classify_operation_with_headers,
};

#[test]
fn classifies_common_s3_operations_without_allocating_route_labels() {
    let cases = [
        (Method::GET, "/", S3Operation::ListBuckets),
        (Method::PUT, "/bucket", S3Operation::CreateBucket),
        (Method::HEAD, "/bucket", S3Operation::HeadBucket),
        (Method::DELETE, "/bucket", S3Operation::DeleteBucket),
        (Method::GET, "/bucket", S3Operation::ListObjects),
        (Method::POST, "/bucket", S3Operation::PostObject),
        (Method::GET, "/bucket/key", S3Operation::GetObject),
        (Method::HEAD, "/bucket/key", S3Operation::HeadObject),
        (Method::PUT, "/bucket/key", S3Operation::PutObject),
        (Method::DELETE, "/bucket/key", S3Operation::DeleteObject),
        (
            Method::GET,
            "/bucket?list-type=2&prefix=logs%2F",
            S3Operation::ListObjects,
        ),
        (
            Method::POST,
            "/bucket/key?uploads",
            S3Operation::CreateMultipartUpload,
        ),
        (
            Method::PUT,
            "/bucket/key?partNumber=1&uploadId=abc",
            S3Operation::UploadPart,
        ),
        (
            Method::POST,
            "/bucket/key?uploadId=abc",
            S3Operation::CompleteMultipartUpload,
        ),
        (
            Method::GET,
            "/bucket/key?uploadId=abc",
            S3Operation::ListParts,
        ),
        (
            Method::GET,
            "/bucket?uploads",
            S3Operation::ListMultipartUploads,
        ),
        (Method::POST, "/bucket?delete", S3Operation::DeleteObjects),
        (
            Method::GET,
            "/bucket?versioning",
            S3Operation::GetBucketSubresource,
        ),
        (
            Method::PUT,
            "/bucket/key?tagging",
            S3Operation::PutObjectSubresource,
        ),
        (
            Method::DELETE,
            "/bucket/key?uploadId=abc",
            S3Operation::AbortMultipartUpload,
        ),
    ];

    for (method, uri, expected) in cases {
        let uri: Uri = uri.parse().expect("valid test URI");
        assert_eq!(classify_operation(&method, &uri), expected);
    }
}

#[test]
fn distinguishes_copy_operations_without_dynamic_labels() {
    let mut headers = HeaderMap::new();
    headers.insert(
        "x-amz-copy-source",
        HeaderValue::from_static("/source-bucket/source-key"),
    );

    let copy: Uri = "/bucket/key".parse().expect("valid copy URI");
    assert_eq!(
        classify_operation_with_headers(&Method::PUT, &copy, &headers),
        S3Operation::CopyObject
    );

    let part_copy: Uri = "/bucket/key?partNumber=1&uploadId=abc"
        .parse()
        .expect("valid part-copy URI");
    assert_eq!(
        classify_operation_with_headers(&Method::PUT, &part_copy, &headers),
        S3Operation::UploadPartCopy
    );
}

#[test]
fn records_operation_bytes_latency_and_failure_in_fixed_counters() {
    let metrics = RequestMetrics::default();
    metrics.record(RequestRecord {
        operation: S3Operation::GetObject,
        request_bytes: 11,
        response_bytes: 29,
        latency_micros: 37,
        failed: true,
    });

    let snapshot = metrics.snapshot();
    assert_eq!(snapshot.operations[S3Operation::GetObject.as_index()], 1);
    assert_eq!(snapshot.requests, 1);
    assert_eq!(snapshot.failures, 1);
    assert_eq!(snapshot.request_bytes, 11);
    assert_eq!(snapshot.response_bytes, 29);
    assert_eq!(snapshot.latency_micros, 37);
}
