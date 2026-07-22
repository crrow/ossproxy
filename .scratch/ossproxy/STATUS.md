# OSSProxy — progress snapshot

_Last updated: 2026-07-22._

A sidecar S3 proxy that re-signs every request with backend credentials, shielding
the app from OSS-vendor differences. Zig implementation. See `CONTEXT.md` and
`docs/adr/`.

## Architecture (as built)

Single-threaded, completion-based **libxev** event loop (see `docs/adr/0003`). No
`std.http` — Zig 0.16's evented `std.Io` backends don't compile; libxev is pure
Zig, targets 0.16, and keeps caller-owned buffers (O(1) streaming).

| Module | Role |
|---|---|
| `zig/src/main.zig` | libxev `Loop` + listener + accept loop + heap-allocated static connection pool (256) + SIGPIPE ignore |
| `zig/src/connection.zig` | per-connection state machine: read request head → SigV4 re-sign → send rewritten head → full-duplex byte pump (O(1) buffers, backpressure) → op-counted teardown; 30 s idle timeout |
| `zig/src/sigv4.zig` | SigV4 signer, `UNSIGNED-PAYLOAD`, session-token; **botocore-cross-validated** |
| `zig/src/credentials.zig` | `CredentialProvider`: `StaticProvider` + `StsProvider` refresh engine |
| `zig/src/config.zig` | env config |
| `zig/src/httpx.zig` | amz-date / target split / wall-clock (libc `clock_gettime`) |
| `zig/src/event.zig` | backend select: **epoll on Linux** (io_uring blocked by container seccomp), kqueue on macOS |
| dep | `libxev` (pinned by hash in `build.zig.zon`) |

## Build / run / test

```bash
cd zig
zig build test                              # unit tests (15/15)
zig build -Doptimize=ReleaseSafe             # native (kqueue)
zig build -Dtarget=aarch64-linux-musl -Doptimize=ReleaseSafe   # Linux static (epoll)
OSSPROXY_LISTEN=127.0.0.1:9200 OSSPROXY_BACKEND_ENDPOINT=http://127.0.0.1:9001 \
  OSSPROXY_ACCESS_KEY=… OSSPROXY_SECRET_KEY=… OSSPROXY_REGION=us-east-1 \
  ./zig-out/bin/ossproxy
```

## Validated (vs real MinIO)

- ✅ All S3 ops: create-bucket, PUT, GET (round-trip), HEAD, ListObjectsV2, DELETE.
- ✅ 100 MB multipart, 10-way concurrent — byte-exact round-trip.
- ✅ **O(1) streaming**: RSS flat across 100 MB transfers (no object buffering).
- ✅ Concurrency: single-thread event-loop multiplexing, no thread-per-conn blowup.
- ✅ Both **macOS/kqueue** and **Linux/epoll-in-container** (Alpine, musl static).
- ✅ SIGPIPE-safe; 30 s idle timeout; op-counted teardown → 0 leaks, 0 errors.
- ✅ 15/15 unit tests; `zig fmt` clean; builds `ReleaseSafe`.

## Production-readiness backlog

**P0 (ship-blockers)**
- [x] Linux path validated (epoll, not io_uring — seccomp) — **done**
- [x] SIGPIPE ignore — **done**
- [x] Idle timeout — **done**
- [ ] Graceful error responses to client (502 backend-down, 400 malformed) instead of silent connection drop
- [ ] SIGTERM graceful shutdown (k8s pod termination)
- [ ] Client keep-alive (currently `Connection: close` per request → connection churn)

**P1**
- [ ] Health endpoint `/live` `/ready` answered by the proxy (k8s probes)
- [ ] Configurable idle timeout / pool size / buffer size (env)
- [ ] Backend hostname DNS resolution at startup (currently IP-only; vendor endpoints are hostnames)
- [ ] Async credential refresh (StsProvider must not block the loop)
- [ ] Rust `testcontainers` integration test (automate the MinIO verification)
- [ ] Overhead benchmark: direct-vs-proxy latency/throughput numbers

**P2**
- [ ] Operation tracking / metrics (the deferred "track every S3 op" feature)
- [ ] `tests/s3-compat` conformance run through the proxy
- [ ] Deployment: Dockerfile + k8s sidecar manifest
- [ ] Fuzz the HTTP head parser and SigV4
- [ ] Tune pool/buffer sizing for the sidecar (idle RSS ~48 MB at 256 conns)
- [ ] Real `StsProvider` ↔ api-server transport (blocked on the wire/auth contract)
