# OSSProxy performance baseline

Baseline date: 2026-07-22. Build: Rust 1.97.1, `--release`, Pingora 0.8.1. Host: Apple M3 Max (16 logical CPUs), Darwin arm64. OSSProxy used one worker thread, one warm downstream connection, and a pooled warm HTTP/1.1 Backend connection. The Backend was an in-process loopback server with no storage or TLS latency. This run includes browser POST-policy support and the pinned `pingora-core` buffer-seeding patch.

Command:

```sh
cargo build --release -p ossproxy-server -p ossproxy-bench
./target/release/ossproxy-bench
```

Observed run:

```text
small object: 1024 B, 5000 requests
  direct: p50 85 us, p95 99 us, p99 138 us, 11493 req/s
  proxy : p50 250 us, p95 287 us, p99 325 us, 3929 req/s

large object: 1 MiB, 200 requests
  direct: 6827.4 MiB/s, p50 141 us, p99 256 us
  proxy : 2571.5 MiB/s, p50 381 us, p99 487 us

large upload: 1 MiB, 200 requests
  direct: 5994.8 MiB/s, p50 159 us, p99 187 us
  proxy : 2942.7 MiB/s, p50 339 us, p99 365 us
```

This is a worst-case relative-overhead comparison: the direct Backend performs no network, TLS, object-store, or disk work, so an additional loopback hop and SigV4 dominate its tens-of-microseconds baseline. The useful absolute results are approximately 165 microseconds added p50 latency for a 1 KiB request, 2.57 GiB/s serial 1 MiB download throughput, and 2.94 GiB/s serial 1 MiB upload throughput on this host. These are a development baseline, not a production capacity claim. The benchmark raises the downstream keepalive request limit so the default 1000-request connection recycling policy is measured separately from the hot path.

## Copy boundary

OSSProxy's filters only observe `Bytes` chunks to increment atomics; they do not aggregate or clone body data. Strict zero-copy is nevertheless not true for Pingora 0.8.1: its HTTP/1 implementation copies chunks into `Bytes`, and the proxy path allocates a bounded retry buffer. `max_retries=1` prevents replay (Pingora counts the initial attempt), but it does not remove that internal buffer.

Browser POST adds a bounded pre-read and policy re-sign only to bucket-level
`multipart/form-data` requests. The ordinary benchmark path above performs one
content-type classification and otherwise uses the same pipeline as before. A
4 MiB browser-upload E2E test blocks after its first 64 KiB of file data and
asserts that the Backend has already received file bytes, guarding against a
future whole-body buffering regression.

The deployment performance gate must be run on Linux with the real Backend/TLS path and concurrent S3 workloads. It should record p50/p95/p99 latency, object throughput, CPU, RSS, allocations, context switches, and connection reuse for small objects, multipart uploads, range reads, and large objects. A strict zero-copy requirement would require patching/replacing Pingora's HTTP/1 body path, not merely changing OSSProxy filters.
