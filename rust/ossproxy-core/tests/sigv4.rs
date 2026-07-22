use std::time::{Duration, SystemTime, UNIX_EPOCH};

use http::{HeaderMap, HeaderValue, Method, Uri};
use ossproxy_core::{
    PostPolicySignatureVersion, SigningCredentials, SigningError, s3_post_policy_authentication,
    sign_s3_request,
};

const SIGNING_TIME_SECONDS: u64 = 1_440_938_160;
const AWS_EXAMPLE_TIME_SECONDS: u64 = 1_369_353_600;

fn credentials() -> SigningCredentials {
    SigningCredentials::temporary(
        "TEMP_ACCESS",
        "temporary-secret",
        "temporary-session-token",
        UNIX_EPOCH + Duration::from_secs(SIGNING_TIME_SECONDS + 3_600),
        "generation-7",
    )
    .expect("valid lease")
}

#[test]
fn matches_the_published_aws_s3_sigv4_get_object_vector() {
    let credentials = SigningCredentials::static_for_dev(
        "AKIAIOSFODNN7EXAMPLE",
        "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
        None,
    )
    .expect("AWS example credentials are valid");
    let mut headers = HeaderMap::new();
    headers.insert(
        "host",
        HeaderValue::from_static("examplebucket.s3.amazonaws.com"),
    );
    headers.insert("range", HeaderValue::from_static("bytes=0-9"));
    headers.insert(
        "x-amz-content-sha256",
        HeaderValue::from_static(
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        ),
    );
    let uri: Uri = "/test.txt".parse().expect("valid AWS example URI");

    sign_s3_request(
        &Method::GET,
        &uri,
        &mut headers,
        "us-east-1",
        &credentials,
        UNIX_EPOCH + Duration::from_secs(AWS_EXAMPLE_TIME_SECONDS),
    )
    .expect("AWS example request is signable");

    assert_eq!(headers["x-amz-date"], "20130524T000000Z");
    let authorization = headers["authorization"]
        .to_str()
        .expect("authorization is text")
        .replace(", ", ",");
    assert_eq!(
        authorization,
        "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request,SignedHeaders=host;range;x-amz-content-sha256;x-amz-date,Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
    );
}

#[test]
fn matches_the_published_aws_s3_sigv4_post_policy_vector() {
    let credentials = SigningCredentials::static_for_dev(
        "AKIAIOSFODNN7EXAMPLE",
        "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
        None,
    )
    .expect("AWS example credentials are valid");
    let policy = b"eyAiZXhwaXJhdGlvbiI6ICIyMDE1LTEyLTMwVDEyOjAwOjAwLjAwMFoiLA0KICAiY29uZGl0aW9ucyI6IFsNCiAgICB7ImJ1Y2tldCI6ICJzaWd2NGV4YW1wbGVidWNrZXQifSwNCiAgICBbInN0YXJ0cy13aXRoIiwgIiRrZXkiLCAidXNlci91c2VyMS8iXSwNCiAgICB7ImFjbCI6ICJwdWJsaWMtcmVhZCJ9LA0KICAgIHsic3VjY2Vzc19hY3Rpb25fcmVkaXJlY3QiOiAiaHR0cDovL3NpZ3Y0ZXhhbXBsZWJ1Y2tldC5zMy5hbWF6b25hd3MuY29tL3N1Y2Nlc3NmdWxfdXBsb2FkLmh0bWwifSwNCiAgICBbInN0YXJ0cy13aXRoIiwgIiRDb250ZW50LVR5cGUiLCAiaW1hZ2UvIl0sDQogICAgeyJ4LWFtei1tZXRhLXV1aWQiOiAiMTQzNjUxMjM2NTEyNzQifSwNCiAgICB7IngtYW16LXNlcnZlci1zaWRlLWVuY3J5cHRpb24iOiAiQUVTMjU2In0sDQogICAgWyJzdGFydHMtd2l0aCIsICIkeC1hbXotbWV0YS10YWciLCAiIl0sDQoNCiAgICB7IngtYW16LWNyZWRlbnRpYWwiOiAiQUtJQUlPU0ZPRE5ON0VYQU1QTEUvMjAxNTEyMjkvdXMtZWFzdC0xL3MzL2F3czRfcmVxdWVzdCJ9LA0KICAgIHsieC1hbXotYWxnb3JpdGhtIjogIkFXUzQtSE1BQy1TSEEyNTYifSwNCiAgICB7IngtYW16LWRhdGUiOiAiMjAxNTEyMjlUMDAwMDAwWiIgfQ0KICBdDQp9";

    let authentication = s3_post_policy_authentication(
        policy,
        PostPolicySignatureVersion::V4,
        "us-east-1",
        &credentials,
        UNIX_EPOCH + Duration::from_hours(403_152),
    )
    .expect("AWS example POST policy is signable");

    assert_eq!(authentication.access_key_id, "AKIAIOSFODNN7EXAMPLE");
    assert_eq!(
        authentication.algorithm.as_deref(),
        Some("AWS4-HMAC-SHA256")
    );
    assert_eq!(authentication.date.as_deref(), Some("20151229T000000Z"));
    assert_eq!(
        authentication.credential.as_deref(),
        Some("AKIAIOSFODNN7EXAMPLE/20151229/us-east-1/s3/aws4_request")
    );
    assert_eq!(
        authentication.signature,
        "8afdbf4008c03f22c2cd3cdb72e4afbb1f6a588f3255ac628749a66d7f09699e"
    );
    assert!(authentication.session_token.is_none());
}

#[test]
fn signs_legacy_post_policies_with_sts_identity_and_hmac_sha1() {
    let credentials = SigningCredentials::temporary(
        "TEMP_ACCESS",
        "temporary-secret",
        "temporary-session-token",
        UNIX_EPOCH + Duration::from_secs(SIGNING_TIME_SECONDS + 3_600),
        "generation-7",
    )
    .expect("valid temporary credentials");

    let authentication = s3_post_policy_authentication(
        b"eyJleHBpcmF0aW9uIjoiMjAzMC0wMS0wMVQwMDowMDowMFoiLCJjb25kaXRpb25zIjpbXX0=",
        PostPolicySignatureVersion::V2,
        "ignored-by-sigv2",
        &credentials,
        UNIX_EPOCH,
    )
    .expect("SigV2 POST policy is signable");

    assert_eq!(authentication.access_key_id, "TEMP_ACCESS");
    assert_eq!(
        authentication.session_token.as_deref(),
        Some("temporary-session-token")
    );
    assert_eq!(authentication.signature, "sBdTwIur09x/xl8fmhSV1qX9nuM=");
    assert!(authentication.algorithm.is_none());
    assert!(authentication.credential.is_none());
    assert!(authentication.date.is_none());
}

#[test]
fn replaces_inbound_auth_with_temporary_sts_signature() {
    let mut headers = HeaderMap::new();
    headers.insert("host", HeaderValue::from_static("s3.example.test"));
    headers.insert(
        "authorization",
        HeaderValue::from_static("untrusted-client-auth"),
    );
    let uri: Uri = "/bucket/key?versionId=3".parse().expect("valid URI");

    sign_s3_request(
        &Method::GET,
        &uri,
        &mut headers,
        "us-east-1",
        &credentials(),
        UNIX_EPOCH + Duration::from_secs(SIGNING_TIME_SECONDS),
    )
    .expect("request is signable");

    let authorization = headers["authorization"].to_str().expect("text header");
    assert!(authorization.starts_with("AWS4-HMAC-SHA256 "));
    assert!(authorization.contains("Credential=TEMP_ACCESS/20150830/us-east-1/s3/aws4_request"));
    assert!(!authorization.contains("untrusted-client-auth"));
    assert_eq!(headers["x-amz-date"], "20150830T123600Z");
    assert_eq!(headers["x-amz-security-token"], "temporary-session-token");
    assert_eq!(
        headers["x-amz-content-sha256"],
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
}

#[test]
fn rejects_signed_aws_chunked_payload_until_chunk_resigning_exists() {
    let mut headers = HeaderMap::new();
    headers.insert("host", HeaderValue::from_static("s3.example.test"));
    headers.insert(
        "x-amz-content-sha256",
        HeaderValue::from_static("STREAMING-AWS4-HMAC-SHA256-PAYLOAD"),
    );
    let uri: Uri = "/bucket/key".parse().expect("valid URI");

    let error = sign_s3_request(
        &Method::PUT,
        &uri,
        &mut headers,
        "us-east-1",
        &credentials(),
        UNIX_EPOCH + Duration::from_secs(SIGNING_TIME_SECONDS),
    )
    .expect_err("signed chunks cannot be forwarded with a header-only resign");

    assert!(
        matches!(error, SigningError::UnsupportedPayloadMode(mode) if mode == "STREAMING-AWS4-HMAC-SHA256-PAYLOAD")
    );
}

#[test]
fn signs_utf8_s3_metadata_without_treating_obs_text_as_binary() {
    let mut headers = HeaderMap::new();
    headers.insert("host", HeaderValue::from_static("s3.example.test"));
    headers.insert(
        "x-amz-meta-title",
        HeaderValue::from_bytes("café".as_bytes()).expect("valid HTTP obs-text"),
    );
    let uri: Uri = "/bucket/key".parse().expect("valid URI");

    sign_s3_request(
        &Method::PUT,
        &uri,
        &mut headers,
        "us-east-1",
        &credentials(),
        UNIX_EPOCH + Duration::from_secs(SIGNING_TIME_SECONDS),
    )
    .expect("UTF-8 metadata can be canonicalized");

    let authorization = headers["authorization"]
        .to_str()
        .expect("authorization is text");
    assert!(authorization.contains("x-amz-meta-title"));
}

#[test]
fn rejects_ambiguous_payload_hash_headers() {
    let credentials = SigningCredentials::temporary(
        "ACCESS",
        "secret",
        "session",
        SystemTime::now() + Duration::from_mins(10),
        "generation-1",
    )
    .expect("valid credentials");
    let mut headers = HeaderMap::new();
    headers.insert("host", HeaderValue::from_static("s3.example.test"));
    headers.append(
        "x-amz-content-sha256",
        HeaderValue::from_static("UNSIGNED-PAYLOAD"),
    );
    headers.append(
        "x-amz-content-sha256",
        HeaderValue::from_static(
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        ),
    );
    let uri: Uri = "/bucket/key".parse().expect("valid URI");

    let error = sign_s3_request(
        &Method::PUT,
        &uri,
        &mut headers,
        "us-east-1",
        &credentials,
        SystemTime::now(),
    )
    .expect_err("ambiguous payload semantics must be rejected");
    assert!(matches!(error, SigningError::AmbiguousPayloadHash));
}
