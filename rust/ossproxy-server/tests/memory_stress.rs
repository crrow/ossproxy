use std::{
    fs,
    io::{Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    process::{Child, Command, Stdio},
    sync::{Arc, Barrier, mpsc},
    thread,
    time::{Duration, Instant},
};

const ACTIVE_UPLOADS: usize = 4;
const UPLOAD_BYTES: usize = 16 * 1024 * 1024;
const EXTRA_REJECTIONS: usize = 64;
const MAX_RSS_GROWTH_BYTES: u64 = 32 * 1024 * 1024;

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn resident_memory_stays_bounded_under_backpressured_large_uploads() {
    let backend = TcpListener::bind("127.0.0.1:0").expect("bind fake backend");
    let backend_addr = backend.local_addr().expect("fake backend address");
    let proxy_addr = unused_address();
    let admin_addr = unused_address();
    let release = Arc::new(Barrier::new(ACTIVE_UPLOADS + 1));
    let (active_tx, active_rx) = mpsc::channel();
    let backend_thread = spawn_backpressured_backend(backend, Arc::clone(&release), active_tx);

    let child = start_proxy(proxy_addr, admin_addr, backend_addr);
    let mut child = ChildGuard(child);
    wait_until_listening(proxy_addr, &mut child.0);
    let baseline_rss = resident_set_bytes(child.0.id());

    let clients = (0..ACTIVE_UPLOADS)
        .map(|_| thread::spawn(move || upload(proxy_addr)))
        .collect::<Vec<_>>();
    for _ in 0..ACTIVE_UPLOADS {
        active_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("all admitted uploads reach the backend");
    }

    // Allow both directions of Pingora's bounded pipeline to fill while the
    // Backend deliberately applies backpressure.
    thread::sleep(Duration::from_millis(250));
    for _ in 0..EXTRA_REJECTIONS {
        assert_overloaded(proxy_addr);
    }
    let saturated_rss = resident_set_bytes(child.0.id());

    if let (Some(baseline), Some(saturated)) = (baseline_rss, saturated_rss) {
        let growth = saturated.saturating_sub(baseline);
        eprintln!("proxy RSS: baseline={baseline} saturated={saturated} growth={growth} bytes");
        assert!(
            growth <= MAX_RSS_GROWTH_BYTES,
            "proxy RSS grew by {growth} bytes with only {ACTIVE_UPLOADS} admitted uploads"
        );
    }

    release.wait();
    for client in clients {
        client.join().expect("upload client exits cleanly");
    }
    backend_thread.join().expect("fake backend exits cleanly");
}

fn spawn_backpressured_backend(
    backend: TcpListener,
    release: Arc<Barrier>,
    active_tx: mpsc::Sender<()>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let workers = (0..ACTIVE_UPLOADS)
            .map(|_| {
                let (stream, _) = backend.accept().expect("proxy connects to backend");
                let worker_release = Arc::clone(&release);
                let worker_active = active_tx.clone();
                thread::spawn(move || {
                    serve_backpressured_upload(stream, &worker_release, &worker_active);
                })
            })
            .collect::<Vec<_>>();
        for worker in workers {
            worker.join().expect("backend worker exits cleanly");
        }
    })
}

fn serve_backpressured_upload(
    mut stream: TcpStream,
    release: &Barrier,
    active_tx: &mpsc::Sender<()>,
) {
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .expect("set backend timeout");
    read_header(&mut stream);
    let mut first_byte = [0_u8; 1];
    stream
        .read_exact(&mut first_byte)
        .expect("read first upload byte");
    active_tx.send(()).expect("signal active upload");
    release.wait();

    let mut remaining = UPLOAD_BYTES - 1;
    let mut buffer = vec![0_u8; 64 * 1024].into_boxed_slice();
    while remaining > 0 {
        let take = remaining.min(buffer.len());
        stream
            .read_exact(&mut buffer[..take])
            .expect("drain upload after memory sample");
        remaining -= take;
    }
    stream
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
        .expect("write backend response");
}

fn upload(proxy_addr: SocketAddr) {
    let mut stream = TcpStream::connect(proxy_addr).expect("connect upload client");
    stream
        .set_write_timeout(Some(Duration::from_secs(20)))
        .expect("set upload write timeout");
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .expect("set upload read timeout");
    let header = format!(
        "PUT /bucket/key HTTP/1.1\r\nHost: {proxy_addr}\r\nx-amz-content-sha256: UNSIGNED-PAYLOAD\r\nContent-Length: {UPLOAD_BYTES}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(header.as_bytes()).expect("write header");
    let buffer = vec![b'x'; 64 * 1024].into_boxed_slice();
    for _ in 0..UPLOAD_BYTES / buffer.len() {
        stream.write_all(&buffer).expect("stream upload chunk");
    }
    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .expect("read upload response");
    assert!(response.starts_with(b"HTTP/1.1 200"));
}

fn assert_overloaded(proxy_addr: SocketAddr) {
    let mut stream = TcpStream::connect(proxy_addr).expect("connect overloaded request");
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .expect("set overloaded timeout");
    let request = format!(
        "PUT /bucket/rejected HTTP/1.1\r\nHost: {proxy_addr}\r\nx-amz-content-sha256: UNSIGNED-PAYLOAD\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        1_u64 << 40
    );
    stream
        .write_all(request.as_bytes())
        .expect("write overloaded request");
    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .expect("read overload response");
    assert!(response.starts_with(b"HTTP/1.1 503"));
    assert!(response.windows(8).any(|window| window == b"SlowDown"));
}

fn read_header(stream: &mut TcpStream) {
    let mut header = Vec::with_capacity(1024);
    let mut byte = [0_u8; 1];
    while !header.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).expect("read request header");
        header.push(byte[0]);
    }
}

fn resident_set_bytes(pid: u32) -> Option<u64> {
    if cfg!(target_os = "linux") {
        let status = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
        let kibibytes = status.lines().find_map(|line| {
            let value = line.strip_prefix("VmRSS:")?.trim();
            value.split_whitespace().next()?.parse::<u64>().ok()
        })?;
        return kibibytes.checked_mul(1024);
    }
    if cfg!(target_os = "macos") {
        let output = Command::new("ps")
            .args(["-o", "rss=", "-p", &pid.to_string()])
            .output()
            .ok()?;
        let kibibytes = String::from_utf8(output.stdout)
            .ok()?
            .trim()
            .parse::<u64>()
            .ok()?;
        return kibibytes.checked_mul(1024);
    }
    None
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
        .env(
            "OSSPROXY_MAX_IN_FLIGHT_REQUESTS",
            ACTIVE_UPLOADS.to_string(),
        )
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start proxy")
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
