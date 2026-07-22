use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn bounds_concurrent_uploads_and_reports_load_shedding() {
    let backend = TcpListener::bind("127.0.0.1:0").expect("bind fake backend");
    let backend_addr = backend.local_addr().expect("fake backend address");
    let proxy_addr = unused_address();
    let admin_addr = unused_address();
    let (request_active_tx, request_active_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let backend_thread = thread::spawn(move || {
        let (mut stream, _) = backend.accept().expect("proxy connects to backend");
        read_one_byte_upload(&mut stream);
        request_active_tx
            .send(())
            .expect("signal active backend request");
        release_rx.recv().expect("release backend response");
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
            .expect("write backend response");
    });

    let child = start_proxy(proxy_addr, admin_addr, backend_addr);
    let mut child = ChildGuard(child);
    wait_until_listening(proxy_addr, &mut child.0);

    let mut admitted = TcpStream::connect(proxy_addr).expect("connect admitted upload");
    admitted
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("set admitted timeout");
    write_upload(&mut admitted, proxy_addr, 1, b"x");
    request_active_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("first request remains active");

    let mut rejected = TcpStream::connect(proxy_addr).expect("connect overloaded upload");
    rejected
        .set_read_timeout(Some(Duration::from_secs(3)))
        .expect("set rejected timeout");
    write_upload(&mut rejected, proxy_addr, 1_u64 << 40, b"");
    let rejected_response = read_to_end(&mut rejected);
    assert!(
        rejected_response.starts_with("HTTP/1.1 503"),
        "{rejected_response}"
    );
    assert!(
        rejected_response.contains("<Code>SlowDown</Code>"),
        "{rejected_response}"
    );

    let metrics = get(admin_addr, "/metrics");
    assert!(
        metrics.contains("ossproxy_request_admission_limit 1"),
        "{metrics}"
    );
    assert!(metrics.contains("ossproxy_requests_active 1"), "{metrics}");
    assert!(
        metrics.contains("ossproxy_requests_active_high_watermark 1"),
        "{metrics}"
    );
    assert!(
        metrics.contains("ossproxy_admission_rejections_total 1"),
        "{metrics}"
    );

    release_tx.send(()).expect("release admitted request");
    let admitted_response = read_to_end(&mut admitted);
    assert!(admitted_response.starts_with("HTTP/1.1 200"));
    assert!(admitted_response.ends_with("ok"));
    backend_thread.join().expect("fake backend exits cleanly");
}

fn start_proxy(proxy_addr: SocketAddr, admin_addr: SocketAddr, backend_addr: SocketAddr) -> Child {
    Command::new(env!("CARGO_BIN_EXE_ossproxy-server"))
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
        .env(
            "OSSPROXY_STATIC_SESSION_TOKEN",
            "control-plane-session-token",
        )
        .env("OSSPROXY_MAX_IN_FLIGHT_REQUESTS", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start proxy")
}

fn write_upload(stream: &mut TcpStream, proxy_addr: SocketAddr, length: u64, body: &[u8]) {
    let header = format!(
        "PUT /bucket/key HTTP/1.1\r\nHost: {proxy_addr}\r\nx-amz-content-sha256: UNSIGNED-PAYLOAD\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(header.as_bytes()).expect("write header");
    stream.write_all(body).expect("write body");
    stream.flush().expect("flush upload");
}

fn read_one_byte_upload(stream: &mut TcpStream) {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("set backend timeout");
    let mut received = Vec::with_capacity(1024);
    let mut byte = [0_u8; 1];
    while !received.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).expect("read request header");
        received.push(byte[0]);
    }
    stream.read_exact(&mut byte).expect("read upload body");
}

fn get(address: SocketAddr, path: &str) -> String {
    let mut stream = TcpStream::connect(address).expect("connect admin endpoint");
    stream
        .write_all(
            format!("GET {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .expect("write admin request");
    read_to_end(&mut stream)
}

fn read_to_end(stream: &mut TcpStream) -> String {
    let mut response = Vec::new();
    stream.read_to_end(&mut response).expect("read response");
    String::from_utf8(response).expect("text response")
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
