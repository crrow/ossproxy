use std::{
    env,
    error::Error,
    io::{Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const SMALL_RESPONSE_BYTES: usize = 1024;
const LARGE_RESPONSE_BYTES: usize = 1024 * 1024;
const LARGE_UPLOAD_BYTES: usize = 1024 * 1024;

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[derive(Debug)]
struct RunResult {
    samples_micros: Vec<u64>,
    elapsed: Duration,
    transferred_bytes: usize,
}

struct BenchmarkResults {
    direct_small: RunResult,
    proxy_small: RunResult,
    direct_large: RunResult,
    proxy_large: RunResult,
    direct_upload: RunResult,
    proxy_upload: RunResult,
}

fn main() -> Result<(), Box<dyn Error>> {
    let small_requests = env_usize("OSSPROXY_BENCH_SMALL_REQUESTS", 5_000)?;
    let large_requests = env_usize("OSSPROXY_BENCH_LARGE_REQUESTS", 200)?;
    let upload_requests = env_usize("OSSPROXY_BENCH_UPLOAD_REQUESTS", 200)?;
    let backend = FakeBackend::start()?;
    let (proxy_addr, mut proxy) = start_proxy(backend.address)?;
    wait_until_listening(proxy_addr, &mut proxy.0)?;

    let results = run_benchmark(
        backend.address,
        proxy_addr,
        small_requests,
        large_requests,
        upload_requests,
    )?;
    print_report(&results, small_requests, large_requests, upload_requests);
    Ok(())
}

fn start_proxy(backend_addr: SocketAddr) -> Result<(SocketAddr, ChildGuard), Box<dyn Error>> {
    let proxy_addr = unused_address()?;
    let admin_addr = unused_address()?;
    let server_binary = env::current_exe()?.with_file_name("ossproxy-server");
    if !server_binary.is_file() {
        return Err(format!(
            "{} is missing; build both release binaries first",
            server_binary.display()
        )
        .into());
    }
    let server_stderr = if env::var_os("OSSPROXY_BENCH_SERVER_LOG").is_some() {
        Stdio::inherit()
    } else {
        Stdio::null()
    };
    let child = Command::new(server_binary)
        .env("OSSPROXY_LISTEN", proxy_addr.to_string())
        .env("OSSPROXY_ADMIN_LISTEN", admin_addr.to_string())
        .env(
            "OSSPROXY_BACKEND_ENDPOINT",
            format!("http://{backend_addr}"),
        )
        .env("OSSPROXY_BACKEND_REGION", "bench-region-1")
        .env("OSSPROXY_CREDENTIAL_PROVIDER", "static-dev")
        .env("OSSPROXY_STATIC_ACCESS_KEY_ID", "BENCH_TEMP_ACCESS")
        .env(
            "OSSPROXY_STATIC_SECRET_ACCESS_KEY",
            "bench-temporary-secret",
        )
        .env("OSSPROXY_STATIC_SESSION_TOKEN", "bench-session-token")
        // Keep connection recycling out of the hot-path latency measurement.
        .env("OSSPROXY_DOWNSTREAM_KEEPALIVE_REQUEST_LIMIT", "100000")
        .stdout(Stdio::null())
        .stderr(server_stderr)
        .spawn()?;
    Ok((proxy_addr, ChildGuard(child)))
}

fn run_benchmark(
    backend_addr: SocketAddr,
    proxy_addr: SocketAddr,
    small_requests: usize,
    large_requests: usize,
    upload_requests: usize,
) -> Result<BenchmarkResults, Box<dyn Error>> {
    // Warm both connection pools before recording samples.
    phase(
        "warm direct small",
        run_gets(backend_addr, "/bench/small", 100, SMALL_RESPONSE_BYTES),
    )?;
    phase(
        "warm proxy small",
        run_gets(proxy_addr, "/bench/small", 100, SMALL_RESPONSE_BYTES),
    )?;
    phase(
        "warm direct large",
        run_gets(backend_addr, "/bench/large", 5, LARGE_RESPONSE_BYTES),
    )?;
    phase(
        "warm proxy large",
        run_gets(proxy_addr, "/bench/large", 5, LARGE_RESPONSE_BYTES),
    )?;
    phase(
        "warm direct upload",
        run_puts(backend_addr, "/bench/upload", 5, LARGE_UPLOAD_BYTES),
    )?;
    phase(
        "warm proxy upload",
        run_puts(proxy_addr, "/bench/upload", 5, LARGE_UPLOAD_BYTES),
    )?;

    let direct_small = phase(
        "direct small",
        run_gets(
            backend_addr,
            "/bench/small",
            small_requests,
            SMALL_RESPONSE_BYTES,
        ),
    )?;
    let proxy_small = phase(
        "proxy small",
        run_gets(
            proxy_addr,
            "/bench/small",
            small_requests,
            SMALL_RESPONSE_BYTES,
        ),
    )?;
    let direct_large = phase(
        "direct large",
        run_gets(
            backend_addr,
            "/bench/large",
            large_requests,
            LARGE_RESPONSE_BYTES,
        ),
    )?;
    let proxy_large = phase(
        "proxy large",
        run_gets(
            proxy_addr,
            "/bench/large",
            large_requests,
            LARGE_RESPONSE_BYTES,
        ),
    )?;
    let direct_upload = phase(
        "direct upload",
        run_puts(
            backend_addr,
            "/bench/upload",
            upload_requests,
            LARGE_UPLOAD_BYTES,
        ),
    )?;
    let proxy_upload = phase(
        "proxy upload",
        run_puts(
            proxy_addr,
            "/bench/upload",
            upload_requests,
            LARGE_UPLOAD_BYTES,
        ),
    )?;

    Ok(BenchmarkResults {
        direct_small,
        proxy_small,
        direct_large,
        proxy_large,
        direct_upload,
        proxy_upload,
    })
}

fn print_report(
    results: &BenchmarkResults,
    small_requests: usize,
    large_requests: usize,
    upload_requests: usize,
) {
    println!("ossproxy loopback HTTP/1 release benchmark");
    println!("small object: {SMALL_RESPONSE_BYTES} B, {small_requests} requests");
    print_latency("direct", &results.direct_small);
    print_latency("proxy ", &results.proxy_small);
    println!(
        "  overhead: p50 {:+.1}%, p99 {:+.1}%, throughput {:+.1}%",
        relative(
            micros_as_seconds(percentile(&results.proxy_small.samples_micros, 50)),
            micros_as_seconds(percentile(&results.direct_small.samples_micros, 50))
        ),
        relative(
            micros_as_seconds(percentile(&results.proxy_small.samples_micros, 99)),
            micros_as_seconds(percentile(&results.direct_small.samples_micros, 99))
        ),
        relative(rps(&results.proxy_small), rps(&results.direct_small))
    );
    println!(
        "large object: {} MiB, {large_requests} requests",
        LARGE_RESPONSE_BYTES / 1024 / 1024
    );
    print_throughput("direct", &results.direct_large);
    print_throughput("proxy ", &results.proxy_large);
    println!(
        "  throughput delta: {:+.1}%",
        relative(
            mib_per_second(&results.proxy_large),
            mib_per_second(&results.direct_large)
        )
    );
    println!("large upload: 1 MiB, {upload_requests} requests");
    print_throughput("direct", &results.direct_upload);
    print_throughput("proxy ", &results.proxy_upload);
    println!(
        "  throughput delta: {:+.1}%",
        relative(
            mib_per_second(&results.proxy_upload),
            mib_per_second(&results.direct_upload)
        )
    );
}

fn phase<T>(name: &str, result: Result<T, Box<dyn Error>>) -> Result<T, Box<dyn Error>> {
    result.map_err(|error| format!("{name}: {error}").into())
}

fn run_gets(
    address: SocketAddr,
    path: &str,
    requests: usize,
    expected_bytes: usize,
) -> Result<RunResult, Box<dyn Error>> {
    let mut stream = TcpStream::connect(address)?;
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: benchmark-client-auth\r\nConnection: keep-alive\r\n\r\n"
    );
    let mut samples_micros = Vec::with_capacity(requests);
    let started = Instant::now();
    for request_index in 0..requests {
        let request_started = Instant::now();
        stream
            .write_all(request.as_bytes())
            .map_err(|error| format!("request {request_index}: write failed: {error}"))?;
        read_response(&mut stream, expected_bytes)
            .map_err(|error| format!("request {request_index}: {error}"))?;
        samples_micros
            .push(u64::try_from(request_started.elapsed().as_micros()).unwrap_or(u64::MAX));
    }
    Ok(RunResult {
        samples_micros,
        elapsed: started.elapsed(),
        transferred_bytes: expected_bytes * requests,
    })
}

fn run_puts(
    address: SocketAddr,
    path: &str,
    requests: usize,
    body_bytes: usize,
) -> Result<RunResult, Box<dyn Error>> {
    let mut stream = TcpStream::connect(address)?;
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    let header = format!(
        "PUT {path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: benchmark-client-auth\r\nx-amz-content-sha256: UNSIGNED-PAYLOAD\r\nContent-Length: {body_bytes}\r\nConnection: keep-alive\r\n\r\n"
    );
    let body = vec![b'u'; body_bytes].into_boxed_slice();
    let mut samples_micros = Vec::with_capacity(requests);
    let started = Instant::now();
    for request_index in 0..requests {
        let request_started = Instant::now();
        stream
            .write_all(header.as_bytes())
            .and_then(|()| stream.write_all(&body))
            .map_err(|error| format!("request {request_index}: upload failed: {error}"))?;
        read_response(&mut stream, 0)
            .map_err(|error| format!("request {request_index}: {error}"))?;
        samples_micros
            .push(u64::try_from(request_started.elapsed().as_micros()).unwrap_or(u64::MAX));
    }
    Ok(RunResult {
        samples_micros,
        elapsed: started.elapsed(),
        transferred_bytes: body_bytes * requests,
    })
}

fn read_response(stream: &mut TcpStream, expected_bytes: usize) -> Result<(), Box<dyn Error>> {
    let mut header = Vec::with_capacity(256);
    let mut byte = [0_u8; 1];
    while !header.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte)?;
        header.push(byte[0]);
    }
    if !header.starts_with(b"HTTP/1.1 200") {
        return Err(format!("unexpected response: {}", String::from_utf8_lossy(&header)).into());
    }
    let mut received = 0;
    let mut buffer = vec![0_u8; 64 * 1024].into_boxed_slice();
    while received < expected_bytes {
        let take = (expected_bytes - received).min(buffer.len());
        let read = stream
            .read(&mut buffer[..take])
            .map_err(|error| format!("body read failed after {received} bytes: {error}"))?;
        if read == 0 {
            return Err(format!(
                "response ended after {received} of {expected_bytes} body bytes; headers: {}",
                String::from_utf8_lossy(&header)
            )
            .into());
        }
        received += read;
    }
    Ok(())
}

struct FakeBackend {
    address: SocketAddr,
    stopping: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl FakeBackend {
    fn start() -> Result<Self, Box<dyn Error>> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        let stopping = Arc::new(AtomicBool::new(false));
        let thread_stopping = Arc::clone(&stopping);
        let thread = thread::spawn(move || {
            while !thread_stopping.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        if stream.set_nonblocking(false).is_ok() {
                            thread::spawn(move || serve_connection(stream));
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(1));
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(Self {
            address,
            stopping,
            thread: Some(thread),
        })
    }
}

impl Drop for FakeBackend {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn serve_connection(mut stream: TcpStream) {
    let small = vec![b's'; SMALL_RESPONSE_BYTES];
    let large = vec![b'l'; LARGE_RESPONSE_BYTES];
    let mut request_body_buffer = vec![0_u8; 64 * 1024].into_boxed_slice();
    loop {
        let mut header = Vec::with_capacity(512);
        let mut byte = [0_u8; 1];
        while !header.ends_with(b"\r\n\r\n") {
            if let Err(error) = stream.read_exact(&mut byte) {
                if env::var_os("OSSPROXY_BENCH_SERVER_LOG").is_some() {
                    eprintln!("fake backend request read failed: {error}");
                }
                return;
            }
            header.push(byte[0]);
            if header.len() > 64 * 1024 {
                return;
            }
        }
        let Ok(request_body_bytes) = request_content_length(&header) else {
            return;
        };
        let mut remaining = request_body_bytes;
        while remaining > 0 {
            let take = remaining.min(request_body_buffer.len());
            if stream.read_exact(&mut request_body_buffer[..take]).is_err() {
                return;
            }
            remaining -= take;
        }
        let response_body: &[u8] = if header.starts_with(b"PUT ") {
            &[]
        } else if header.starts_with(b"GET /bench/large ") {
            &large
        } else {
            &small
        };
        let response_header = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n",
            response_body.len()
        );
        if let Err(error) = stream.write_all(response_header.as_bytes()) {
            if env::var_os("OSSPROXY_BENCH_SERVER_LOG").is_some() {
                eprintln!("fake backend response header write failed: {error}");
            }
            return;
        }
        if let Err(error) = stream.write_all(response_body) {
            if env::var_os("OSSPROXY_BENCH_SERVER_LOG").is_some() {
                eprintln!("fake backend response body write failed: {error}");
            }
            return;
        }
    }
}

fn request_content_length(header: &[u8]) -> Result<usize, ()> {
    let header = std::str::from_utf8(header).map_err(|_| ())?;
    for line in header.lines().skip(1) {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.eq_ignore_ascii_case("content-length") {
            return value.trim().parse().map_err(|_| ());
        }
    }
    Ok(0)
}

fn percentile(samples: &[u64], percentile: usize) -> u64 {
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    let index = (sorted.len() - 1) * percentile / 100;
    sorted[index]
}

fn rps(result: &RunResult) -> f64 {
    let requests = u32::try_from(result.samples_micros.len()).unwrap_or(u32::MAX);
    f64::from(requests) / result.elapsed.as_secs_f64()
}

fn mib_per_second(result: &RunResult) -> f64 {
    let mebibytes = result.transferred_bytes / (1024 * 1024);
    let mebibytes = u32::try_from(mebibytes).unwrap_or(u32::MAX);
    f64::from(mebibytes) / result.elapsed.as_secs_f64()
}

fn relative(value: f64, baseline: f64) -> f64 {
    (value / baseline - 1.0) * 100.0
}

fn micros_as_seconds(value: u64) -> f64 {
    Duration::from_micros(value).as_secs_f64()
}

fn print_latency(label: &str, result: &RunResult) {
    println!(
        "  {label}: p50 {:>4} us, p95 {:>4} us, p99 {:>4} us, {:>8.0} req/s",
        percentile(&result.samples_micros, 50),
        percentile(&result.samples_micros, 95),
        percentile(&result.samples_micros, 99),
        rps(result)
    );
}

fn print_throughput(label: &str, result: &RunResult) {
    println!(
        "  {label}: {:>7.1} MiB/s, p50 {:>4} us, p99 {:>4} us",
        mib_per_second(result),
        percentile(&result.samples_micros, 50),
        percentile(&result.samples_micros, 99)
    );
}

fn env_usize(name: &str, default: usize) -> Result<usize, Box<dyn Error>> {
    let value = env::var(name).map_or_else(|_| Ok(default), |value| value.parse::<usize>())?;
    if value == 0 {
        return Err(format!("{name} must be greater than zero").into());
    }
    Ok(value)
}

fn unused_address() -> Result<SocketAddr, Box<dyn Error>> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    Ok(listener.local_addr()?)
}

fn wait_until_listening(address: SocketAddr, child: &mut Child) -> Result<(), Box<dyn Error>> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if TcpStream::connect(address).is_ok() {
            return Ok(());
        }
        if let Some(status) = child.try_wait()? {
            return Err(format!("proxy exited before becoming ready: {status}").into());
        }
        if Instant::now() >= deadline {
            return Err("proxy did not become ready".into());
        }
        thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(test)]
mod tests {
    use super::{percentile, request_content_length};

    #[test]
    fn percentile_uses_nearest_lower_rank() {
        let samples = [50, 10, 40, 20, 30];
        assert_eq!(percentile(&samples, 50), 30);
        assert_eq!(percentile(&samples, 99), 40);
    }

    #[test]
    fn parses_content_length_case_insensitively() {
        assert_eq!(
            request_content_length(b"PUT / HTTP/1.1\r\ncOnTeNt-LeNgTh: 1048576\r\n\r\n"),
            Ok(1_048_576)
        );
        assert!(request_content_length(b"PUT / HTTP/1.1\r\nContent-Length: nope\r\n\r\n").is_err());
    }
}
