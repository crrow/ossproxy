use std::time::{Duration, SystemTime};

use http::{HeaderMap, HeaderValue, Method, Uri};
use ossproxy_core::sign_s3_request;
use ossproxy_credentials::{
    HttpStsClient, HttpStsClientConfigError, HttpStsClientSettings, StsClient,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

#[tokio::test]
async fn acquires_bounded_temporary_credentials_and_uses_them_for_signing() {
    let expires_at = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("system clock follows Unix epoch")
        .as_secs()
        + 600;
    let body = format!(
        r#"{{"access_key_id":"CONTROL_ACCESS","secret_access_key":"control-secret","session_token":"control-session","expires_at_unix_seconds":{expires_at},"generation":"generation-http-9"}}"#
    );
    let endpoint = serve_once(body, None).await;
    let client = HttpStsClient::new(&endpoint, None, &HttpStsClientSettings::default())
        .expect("valid loopback control-plane endpoint");

    let credentials = client
        .acquire()
        .await
        .expect("credential exchange succeeds");
    assert_eq!(credentials.generation(), "generation-http-9");
    assert!(credentials.is_usable_at(SystemTime::now(), Duration::from_mins(5)));

    let mut headers = HeaderMap::new();
    headers.insert("host", HeaderValue::from_static("s3.example.test"));
    let uri: Uri = "/bucket/key".parse().expect("valid S3 URI");
    sign_s3_request(
        &Method::GET,
        &uri,
        &mut headers,
        "us-east-1",
        &credentials,
        SystemTime::now(),
    )
    .expect("acquired credentials sign requests");
    assert!(
        headers["authorization"]
            .to_str()
            .expect("authorization is text")
            .contains("Credential=CONTROL_ACCESS/")
    );
    assert_eq!(headers["x-amz-security-token"], "control-session");
}

#[tokio::test]
async fn rejects_an_oversized_control_plane_response_before_reading_its_body() {
    let endpoint = serve_once("{}".to_owned(), Some(1_024)).await;
    let client = HttpStsClient::new(
        &endpoint,
        None,
        &HttpStsClientSettings {
            maximum_response_bytes: 32,
            ..HttpStsClientSettings::default()
        },
    )
    .expect("valid bounded client");

    let error = client
        .acquire()
        .await
        .expect_err("declared oversized response is rejected");
    assert_eq!(
        error.to_string(),
        "STS control-plane response exceeded the configured bound"
    );
}

#[test]
fn rejects_unsafe_or_ambiguous_control_plane_endpoints() {
    for (endpoint, expected) in [
        (
            "http://api.example.test/v1/sts",
            HttpStsClientConfigError::InsecureHttp,
        ),
        (
            "https://user:secret@api.example.test/v1/sts",
            HttpStsClientConfigError::EndpointCredentials,
        ),
        (
            "https://api.example.test/v1/sts?tenant=one",
            HttpStsClientConfigError::EndpointQueryOrFragment,
        ),
    ] {
        let error = HttpStsClient::new(endpoint, None, &HttpStsClientSettings::default())
            .expect_err("unsafe endpoint must fail client construction");
        assert_eq!(
            std::mem::discriminant(&error),
            std::mem::discriminant(&expected)
        );
    }
}

async fn serve_once(body: String, declared_length: Option<usize>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind fake control plane");
    let address = listener.local_addr().expect("fake control-plane address");
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept STS request");
        let mut request = Vec::new();
        let mut buffer = [0_u8; 1_024];
        while !request.windows(4).any(|window| window == b"\r\n\r\n") {
            let read = stream.read(&mut buffer).await.expect("read STS request");
            assert_ne!(read, 0, "client closed before completing STS headers");
            request.extend_from_slice(&buffer[..read]);
        }
        let request = String::from_utf8(request).expect("STS request headers are text");
        assert!(request.starts_with("POST /v1/sts HTTP/1.1\r\n"));
        assert!(request.contains("accept: application/json\r\n"));

        let length = declared_length.unwrap_or(body.len());
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n{body}"
        );
        stream
            .write_all(response.as_bytes())
            .await
            .expect("write STS response");
    });
    format!("http://{address}/v1/sts")
}
