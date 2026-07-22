use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant, SystemTime},
};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};

const BOUNDARY: &str = "ossproxy-browser-post-e2e";
const FILE_SIZE: usize = 4 * 1024 * 1024;
const FIRST_FILE_CHUNK: usize = 64 * 1024;
const POLICY: &str = "eyJleHBpcmF0aW9uIjoiMjAzMC0wMS0wMVQwMDowMDowMFoiLCJjb25kaXRpb25zIjpbeyJidWNrZXQiOiJidWNrZXQifSxbInN0YXJ0cy13aXRoIiwiJGtleSIsIiJdLHsiYWNsIjoicHJpdmF0ZSJ9LFsiY29udGVudC1sZW5ndGgtcmFuZ2UiLDAsNTI0Mjg4MF1dfQ==";

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn streams_browser_post_file_and_replaces_form_credentials_with_sts() {
    let backend = TcpListener::bind("127.0.0.1:0").expect("bind fake backend");
    let backend_addr = backend.local_addr().expect("fake backend address");
    let sts = TcpListener::bind("127.0.0.1:0").expect("bind fake STS api-server");
    let sts_addr = sts.local_addr().expect("fake STS api-server address");
    let proxy_addr = unused_address();
    let admin_addr = unused_address();
    let (file_started_tx, file_started_rx) = mpsc::channel();
    let (request_tx, request_rx) = mpsc::channel();
    let backend_thread = thread::spawn(move || {
        let (mut stream, _) = backend.accept().expect("proxy connects to backend");
        let request = read_content_length_request(&mut stream, &file_started_tx);
        stream
            .write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .expect("write fake backend response");
        request_tx.send(request).expect("return captured request");
    });
    let sts_thread = thread::spawn(move || serve_sts_once(&sts));

    let child = Command::new(env!("CARGO_BIN_EXE_ossproxy-server"))
        .env("OSSPROXY_LISTEN", proxy_addr.to_string())
        .env("OSSPROXY_ADMIN_LISTEN", admin_addr.to_string())
        .env(
            "OSSPROXY_BACKEND_ENDPOINT",
            format!("http://{backend_addr}"),
        )
        .env("OSSPROXY_BACKEND_REGION", "test-region-1")
        .env("OSSPROXY_CREDENTIAL_PROVIDER", "sts-http")
        .env("OSSPROXY_STS_ENDPOINT", format!("http://{sts_addr}/v1/sts"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start proxy");
    let mut child = ChildGuard(child);
    wait_until_listening(proxy_addr, &mut child.0);

    let preamble = browser_post_preamble();
    let closing = format!("\r\n--{BOUNDARY}--\r\n").into_bytes();
    let file = vec![b'x'; FILE_SIZE];
    let content_length = preamble.len() + file.len() + closing.len();
    let mut client = TcpStream::connect(proxy_addr).expect("connect to proxy");
    client
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("set client timeout");
    let header = format!(
        "POST /bucket HTTP/1.1\r\nHost: {proxy_addr}\r\nAuthorization: untrusted-client-signature\r\nContent-Type: multipart/form-data; boundary={BOUNDARY}\r\nContent-Length: {content_length}\r\nConnection: close\r\n\r\n"
    );
    client.write_all(header.as_bytes()).expect("write header");
    client.write_all(&preamble).expect("write form metadata");
    client
        .write_all(&file[..FIRST_FILE_CHUNK])
        .expect("write first file chunk");
    client.flush().expect("flush first file chunk");

    file_started_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("backend must receive file bytes before downstream upload completes");
    client
        .write_all(&file[FIRST_FILE_CHUNK..])
        .expect("write remaining file");
    client.write_all(&closing).expect("write closing boundary");

    let mut response = Vec::new();
    client.read_to_end(&mut response).expect("read response");
    assert!(response.starts_with(b"HTTP/1.1 204"), "{response:?}");

    let (captured_header, captured_body) = request_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("captured backend request");
    assert_rewritten_browser_post(&captured_header, &captured_body, &file);

    backend_thread.join().expect("fake backend exits cleanly");
    sts_thread
        .join()
        .expect("fake STS api-server exits cleanly");
}

fn assert_rewritten_browser_post(captured_header: &str, captured_body: &[u8], file: &[u8]) {
    let lower_header = captured_header.to_ascii_lowercase();
    assert!(!lower_header.contains("transfer-encoding:"));
    assert!(lower_header.contains(&format!("content-length: {}", captured_body.len())));
    assert!(!lower_header.contains("authorization:"));
    assert_eq!(
        form_field(captured_body, "x-amz-algorithm"),
        b"AWS4-HMAC-SHA256"
    );
    let credential = form_field(captured_body, "x-amz-credential");
    assert!(credential.starts_with(b"CONTROL_PLANE_ACCESS/"));
    assert!(credential.ends_with(b"/test-region-1/s3/aws4_request"));
    assert_eq!(
        form_field(captured_body, "x-amz-security-token"),
        b"control-plane-session-token"
    );
    assert_ne!(
        form_field(captured_body, "x-amz-signature"),
        b"bad-signature"
    );
    assert!(
        !captured_body
            .windows(b"UNTRUSTED_ACCESS".len())
            .any(|window| window == b"UNTRUSTED_ACCESS")
    );

    let policy = BASE64_STANDARD
        .decode(form_field(captured_body, "policy"))
        .expect("rewritten policy is base64");
    let policy = String::from_utf8(policy).expect("rewritten policy is UTF-8 JSON");
    assert!(policy.contains("\"bucket\":\"bucket\""), "{policy}");
    assert!(
        policy.contains("\"x-amz-security-token\":\"control-plane-session-token\""),
        "{policy}"
    );
    assert!(
        policy.contains("\"x-amz-algorithm\":\"AWS4-HMAC-SHA256\""),
        "{policy}"
    );
    assert_eq!(file_content(captured_body), file);
}

#[test]
fn rejects_browser_post_metadata_above_the_configured_memory_limit() {
    let backend = TcpListener::bind("127.0.0.1:0").expect("bind fake backend");
    let backend_addr = backend.local_addr().expect("fake backend address");
    let proxy_addr = unused_address();
    let admin_addr = unused_address();

    let child = Command::new(env!("CARGO_BIN_EXE_ossproxy-server"))
        .env("OSSPROXY_LISTEN", proxy_addr.to_string())
        .env("OSSPROXY_ADMIN_LISTEN", admin_addr.to_string())
        .env(
            "OSSPROXY_BACKEND_ENDPOINT",
            format!("http://{backend_addr}"),
        )
        .env("OSSPROXY_BACKEND_REGION", "test-region-1")
        .env("OSSPROXY_CREDENTIAL_PROVIDER", "static-dev")
        .env("OSSPROXY_STATIC_ACCESS_KEY_ID", "CONTROL_PLANE_ACCESS")
        .env("OSSPROXY_STATIC_SECRET_ACCESS_KEY", "temporary-secret")
        .env("OSSPROXY_MAX_POST_FORM_METADATA_BYTES", "1024")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start proxy");
    let mut child = ChildGuard(child);
    wait_until_listening(proxy_addr, &mut child.0);

    let oversized_value = "m".repeat(2048);
    let body = format!(
        "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"metadata\"\r\n\r\n{oversized_value}\r\n--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"object.bin\"\r\n\r\nx\r\n--{BOUNDARY}--\r\n"
    );
    let mut client = TcpStream::connect(proxy_addr).expect("connect to proxy");
    client
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("set client timeout");
    let header = format!(
        "POST /bucket HTTP/1.1\r\nHost: {proxy_addr}\r\nContent-Type: multipart/form-data; boundary={BOUNDARY}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    client.write_all(header.as_bytes()).expect("write header");
    client.write_all(body.as_bytes()).expect("write body");
    let mut response = Vec::new();
    client.read_to_end(&mut response).expect("read response");
    assert!(response.starts_with(b"HTTP/1.1 400"), "{response:?}");

    drop(backend);
}

#[test]
fn rejects_browser_post_without_content_length_before_contacting_backend() {
    let backend = TcpListener::bind("127.0.0.1:0").expect("bind fake backend");
    backend
        .set_nonblocking(true)
        .expect("make backend listener nonblocking");
    let backend_addr = backend.local_addr().expect("fake backend address");
    let proxy_addr = unused_address();
    let admin_addr = unused_address();

    let child = Command::new(env!("CARGO_BIN_EXE_ossproxy-server"))
        .env("OSSPROXY_LISTEN", proxy_addr.to_string())
        .env("OSSPROXY_ADMIN_LISTEN", admin_addr.to_string())
        .env(
            "OSSPROXY_BACKEND_ENDPOINT",
            format!("http://{backend_addr}"),
        )
        .env("OSSPROXY_BACKEND_REGION", "test-region-1")
        .env("OSSPROXY_CREDENTIAL_PROVIDER", "static-dev")
        .env("OSSPROXY_STATIC_ACCESS_KEY_ID", "CONTROL_PLANE_ACCESS")
        .env("OSSPROXY_STATIC_SECRET_ACCESS_KEY", "temporary-secret")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start proxy");
    let mut child = ChildGuard(child);
    wait_until_listening(proxy_addr, &mut child.0);

    let mut client = TcpStream::connect(proxy_addr).expect("connect to proxy");
    client
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("set client timeout");
    let header = format!(
        "POST /bucket HTTP/1.1\r\nHost: {proxy_addr}\r\nContent-Type: multipart/form-data; boundary={BOUNDARY}\r\nConnection: close\r\n\r\n"
    );
    client.write_all(header.as_bytes()).expect("write header");
    let mut response = Vec::new();
    client.read_to_end(&mut response).expect("read response");
    assert!(response.starts_with(b"HTTP/1.1 411"), "{response:?}");
    assert!(
        matches!(backend.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock),
        "invalid form must not reach the backend"
    );
}

fn browser_post_preamble() -> Vec<u8> {
    let mut body = Vec::new();
    for (name, value) in [
        ("key", "object.bin"),
        ("x-amz-algorithm", "AWS4-HMAC-SHA256"),
        (
            "x-amz-credential",
            "UNTRUSTED_ACCESS/20260101/test-region-1/s3/aws4_request",
        ),
        ("x-amz-date", "20260101T000000Z"),
        ("acl", "private"),
        ("x-amz-signature", "bad-signature"),
        ("policy", POLICY),
        ("Content-Type", "application/octet-stream"),
    ] {
        write!(
            body,
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
        )
        .expect("write multipart field");
    }
    write!(
        body,
        "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"object.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n"
    )
    .expect("write file part header");
    body
}

fn serve_sts_once(listener: &TcpListener) {
    let (mut stream, _) = listener.accept().expect("proxy connects to STS api-server");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("set STS request timeout");
    let request = read_until(&mut stream, b"\r\n\r\n");
    let request = String::from_utf8(request).expect("STS request is text");
    assert!(request.starts_with("POST /v1/sts HTTP/1.1\r\n"));

    let expires_at = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("system clock follows Unix epoch")
        .as_secs()
        + 600;
    let body = format!(
        r#"{{"access_key_id":"CONTROL_PLANE_ACCESS","secret_access_key":"temporary-secret","session_token":"control-plane-session-token","expires_at_unix_seconds":{expires_at},"generation":"browser-post-e2e-1"}}"#
    );
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream
        .write_all(response.as_bytes())
        .expect("write STS response");
}

fn read_content_length_request(
    stream: &mut TcpStream,
    file_started_tx: &mpsc::Sender<()>,
) -> (String, Vec<u8>) {
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("set backend timeout");
    let header = read_until(stream, b"\r\n\r\n");
    let header = String::from_utf8(header).expect("backend request header is text");
    let content_length = header
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length").then(|| {
                value
                    .trim()
                    .parse::<usize>()
                    .expect("numeric content length")
            })
        })
        .expect("request has content length");

    let file_marker =
        b"name=\"file\"; filename=\"object.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n";
    let mut body = Vec::with_capacity(FILE_SIZE + 16 * 1024);
    let mut signalled = false;
    let mut buffer = [0_u8; 16 * 1024];
    while body.len() < content_length {
        let size = (content_length - body.len()).min(buffer.len());
        stream
            .read_exact(&mut buffer[..size])
            .expect("read request body");
        body.extend_from_slice(&buffer[..size]);

        if !signalled
            && find_bytes(&body, file_marker)
                .is_some_and(|start| body.len() > start + file_marker.len())
        {
            file_started_tx
                .send(())
                .expect("signal streamed file bytes");
            signalled = true;
        }
    }
    assert!(signalled, "request ended before file bytes arrived");
    (header, body)
}

fn read_until(stream: &mut TcpStream, delimiter: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(1024);
    let mut byte = [0_u8; 1];
    while !bytes.ends_with(delimiter) {
        stream.read_exact(&mut byte).expect("read framed data");
        bytes.push(byte[0]);
    }
    bytes
}

fn form_field<'a>(body: &'a [u8], name: &str) -> &'a [u8] {
    let marker = format!("name=\"{name}\"");
    let field_start = find_bytes(body, marker.as_bytes()).expect("form field is present");
    let value_start = field_start
        + find_bytes(&body[field_start..], b"\r\n\r\n").expect("form field has header end")
        + 4;
    let value_end = value_start
        + find_bytes(&body[value_start..], format!("\r\n--{BOUNDARY}").as_bytes())
            .expect("form field has boundary");
    &body[value_start..value_end]
}

fn file_content(body: &[u8]) -> &[u8] {
    let marker = b"name=\"file\"; filename=\"object.bin\"";
    let header_start = find_bytes(body, marker).expect("file part is present");
    let content_start = header_start
        + find_bytes(&body[header_start..], b"\r\n\r\n").expect("file part has header end")
        + 4;
    let content_end = content_start
        + find_bytes(
            &body[content_start..],
            format!("\r\n--{BOUNDARY}--\r\n").as_bytes(),
        )
        .expect("file part has closing boundary");
    &body[content_start..content_end]
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn unused_address() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").expect("reserve port");
    listener.local_addr().expect("reserved address")
}

fn wait_until_listening(address: SocketAddr, child: &mut Child) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if TcpStream::connect(address).is_ok() {
            return;
        }
        if let Some(status) = child.try_wait().expect("inspect proxy process") {
            panic!("proxy exited before becoming ready: {status}");
        }
        assert!(Instant::now() < deadline, "proxy did not become ready");
        thread::sleep(Duration::from_millis(25));
    }
}
