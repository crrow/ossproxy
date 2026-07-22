use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant, SystemTime},
};

const BODY_SIZE: usize = 4 * 1024 * 1024;
const FIRST_CHUNK: usize = 64 * 1024;

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn streams_body_and_replaces_client_auth_with_control_plane_sts() {
    let backend = TcpListener::bind("127.0.0.1:0").expect("bind fake backend");
    let backend_addr = backend.local_addr().expect("fake backend address");
    let sts = TcpListener::bind("127.0.0.1:0").expect("bind fake STS api-server");
    let sts_addr = sts.local_addr().expect("fake STS api-server address");
    let proxy_addr = unused_address();
    let admin_addr = unused_address();
    let (first_byte_tx, first_byte_rx) = mpsc::channel();
    let (request_tx, request_rx) = mpsc::channel();
    let backend_thread = thread::spawn(move || {
        let (mut stream, _) = backend.accept().expect("proxy connects to backend");
        let request = read_request(&mut stream, &first_byte_tx);
        stream
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\nbackend-ok",
            )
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

    let body = vec![b'x'; BODY_SIZE];
    let mut client = TcpStream::connect(proxy_addr).expect("connect to proxy");
    client
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("set timeout");
    let header = format!(
        "PUT /bucket/key HTTP/1.1\r\nHost: {proxy_addr}\r\nAuthorization: untrusted-client-signature\r\nx-amz-content-sha256: UNSIGNED-PAYLOAD\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    client.write_all(header.as_bytes()).expect("write header");
    client
        .write_all(&body[..FIRST_CHUNK])
        .expect("write first chunk");
    client.flush().expect("flush first chunk");

    first_byte_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("backend must receive bytes before the downstream body completes");
    client
        .write_all(&body[FIRST_CHUNK..])
        .expect("write remaining body");
    client.flush().expect("flush request");

    let mut response = Vec::new();
    client.read_to_end(&mut response).expect("read response");
    let response = String::from_utf8(response).expect("text response");
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.ends_with("backend-ok"), "{response}");

    let (captured_header, captured_body) = request_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("captured backend request");
    let lower_header = captured_header.to_ascii_lowercase();
    assert!(lower_header.contains(&format!("host: {backend_addr}")));
    assert!(captured_header.contains("Credential=CONTROL_PLANE_ACCESS/"));
    assert!(captured_header.contains("control-plane-session-token"));
    assert!(!captured_header.contains("untrusted-client-signature"));
    assert_eq!(captured_body, body);

    backend_thread.join().expect("fake backend exits cleanly");
    sts_thread
        .join()
        .expect("fake STS api-server exits cleanly");
}

#[test]
fn preserves_unsigned_aws_chunked_trailer_bodies_byte_for_byte() {
    let backend = TcpListener::bind("127.0.0.1:0").expect("bind fake backend");
    let backend_addr = backend.local_addr().expect("fake backend address");
    let proxy_addr = unused_address();
    let admin_addr = unused_address();
    let (first_byte_tx, _first_byte_rx) = mpsc::channel();
    let (request_tx, request_rx) = mpsc::channel();
    let backend_thread = thread::spawn(move || {
        let (mut stream, _) = backend.accept().expect("proxy connects to backend");
        let request = read_request(&mut stream, &first_byte_tx);
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .expect("write fake backend response");
        request_tx.send(request).expect("return captured request");
    });

    let child = Command::new(env!("CARGO_BIN_EXE_ossproxy-server"))
        .env("OSSPROXY_LISTEN", proxy_addr.to_string())
        .env("OSSPROXY_ADMIN_LISTEN", admin_addr.to_string())
        .env(
            "OSSPROXY_BACKEND_ENDPOINT",
            format!("http://{backend_addr}"),
        )
        .env("OSSPROXY_BACKEND_REGION", "test-region-1")
        .env("OSSPROXY_CREDENTIAL_PROVIDER", "static-dev")
        .env("OSSPROXY_STATIC_ACCESS_KEY_ID", "TRAILER_ACCESS")
        .env("OSSPROXY_STATIC_SECRET_ACCESS_KEY", "trailer-secret")
        .env("OSSPROXY_STATIC_SESSION_TOKEN", "trailer-session")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start proxy");
    let mut child = ChildGuard(child);
    wait_until_listening(proxy_addr, &mut child.0);

    let encoded_body = b"3\r\nabc\r\n0\r\nx-amz-checksum-crc32:NSRBwg==\r\n\r\n";
    let mut client = TcpStream::connect(proxy_addr).expect("connect to proxy");
    client
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("set timeout");
    let header = format!(
        "PUT /bucket/trailer HTTP/1.1\r\nHost: {proxy_addr}\r\nAuthorization: untrusted-client-signature\r\nContent-Encoding: aws-chunked\r\nx-amz-content-sha256: STREAMING-UNSIGNED-PAYLOAD-TRAILER\r\nx-amz-decoded-content-length: 3\r\nx-amz-trailer: x-amz-checksum-crc32\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        encoded_body.len()
    );
    client.write_all(header.as_bytes()).expect("write header");
    client
        .write_all(encoded_body)
        .expect("write aws-chunked body");
    let mut response = Vec::new();
    client.read_to_end(&mut response).expect("read response");
    assert!(response.starts_with(b"HTTP/1.1 200"));

    let (captured_header, captured_body) = request_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("captured backend request");
    assert!(captured_header.contains("Credential=TRAILER_ACCESS/"));
    assert!(captured_header.contains("x-amz-content-sha256: STREAMING-UNSIGNED-PAYLOAD-TRAILER"));
    assert_eq!(captured_body, encoded_body);
    backend_thread.join().expect("fake backend exits cleanly");
}

fn serve_sts_once(listener: &TcpListener) {
    let (mut stream, _) = listener.accept().expect("proxy connects to STS api-server");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("set STS request timeout");
    let mut request = Vec::new();
    let mut buffer = [0_u8; 1_024];
    while find_bytes(&request, b"\r\n\r\n").is_none() {
        let read = stream.read(&mut buffer).expect("read STS request");
        assert_ne!(read, 0, "proxy closed incomplete STS request");
        request.extend_from_slice(&buffer[..read]);
    }
    let request = String::from_utf8(request).expect("STS request is text");
    assert!(request.starts_with("POST /v1/sts HTTP/1.1\r\n"));

    let expires_at = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("system clock follows Unix epoch")
        .as_secs()
        + 600;
    let body = format!(
        r#"{{"access_key_id":"CONTROL_PLANE_ACCESS","secret_access_key":"temporary-secret","session_token":"control-plane-session-token","expires_at_unix_seconds":{expires_at},"generation":"streaming-e2e-1"}}"#
    );
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream
        .write_all(response.as_bytes())
        .expect("write STS response");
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

fn read_request(stream: &mut TcpStream, first_byte_tx: &mpsc::Sender<()>) -> (String, Vec<u8>) {
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("set backend timeout");
    let mut received = Vec::with_capacity(BODY_SIZE + 1024);
    let mut buffer = [0_u8; 16 * 1024];
    let header_end = loop {
        let read = stream.read(&mut buffer).expect("read request header");
        assert_ne!(read, 0, "connection ended before request header");
        received.extend_from_slice(&buffer[..read]);
        if let Some(index) = find_bytes(&received, b"\r\n\r\n") {
            break index + 4;
        }
    };
    let header = String::from_utf8(received[..header_end].to_vec()).expect("text request header");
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
        .expect("request content length");

    while received.len() == header_end {
        let read = stream.read(&mut buffer).expect("read first body bytes");
        assert_ne!(read, 0, "connection ended before request body");
        received.extend_from_slice(&buffer[..read]);
    }
    first_byte_tx.send(()).expect("signal streaming progress");

    while received.len() - header_end < content_length {
        let read = stream.read(&mut buffer).expect("read request body");
        assert_ne!(read, 0, "connection ended during request body");
        received.extend_from_slice(&buffer[..read]);
    }
    received.truncate(header_end + content_length);
    (header, received.split_off(header_end))
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}
