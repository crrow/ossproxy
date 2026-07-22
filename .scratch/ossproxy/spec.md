# OSSProxy — MVP Spec (re-signing S3 sidecar)

> **⚠️ Architecture note (2026-07-22).** The data-plane design below (built on
> `std.http` + a thread pool) has been **superseded**. Zig 0.16's evented `std.Io`
> backends don't compile, so the data plane now runs on a single-threaded
> **libxev** event loop (epoll on Linux, kqueue on macOS). See `ADR-0003` for the
> decision and `STATUS.md` for the current architecture, what's validated, and the
> production-readiness backlog. The **Goal / In scope / Out of scope / Acceptance**
> sections here still hold; the module/data-flow/memory sections are historical.

## Goal

Prove an OSSProxy sidecar **works** and adds **~zero overhead**: a Zig proxy that forwards S3 requests to a real S3-compatible backend by re-signing them, shielding the app from vendor differences. This round = the proxy + verification only. Tracking is deferred to a later round.

## In scope

- Re-signing transparent forward proxy (ADR-0001): ignore client SigV4, re-sign each request with backend creds, `UNSIGNED-PAYLOAD` so bodies stream.
- One S3-compatible `HTTP+SigV4` path (MinIO / AWS S3 / Ceph RGW / Aliyun OSS), **path-style** addressing.
- Transparent to all S3 ops; **verified** against GET / HEAD / PUT / DELETE object + ListObjectsV2, including a large object.
- `CredentialProvider` seam with `StaticProvider` (this round). `StsProvider` = interface + stub only.
- Built on Zig 0.16 `std.http` (ADR-0002), TigerStyle throughout (`zig/STYLE.md`).
- Verification via Rust `testcontainers` (MinIO) + an overhead benchmark.

## Out of scope (this round)

- Operation tracking / observability (next round).
- Real STS↔api-server integration (no contract yet; stubbed).
- Special handling for multipart / versioning / copy / batch-delete (transparent forward already carries them; not a verification target).
- Client-signature verification / app auth.
- Unix-domain-socket transport (loopback TCP now; UDS a later optimization).

## Architecture (modules, all under `zig/src/`)

- `main.zig` — load `Config`, create startup arena + `std.http.Client`, listen on loopback, accept loop (keep-alive), one request at a time.
- `config.zig` — `Config` from env: listen addr, backend endpoint (scheme+host+port), region, path-style flag, creds source.
- `credentials.zig` — `CredentialProvider` → `Credentials{ access_key, secret_key, session_token: ?[]const u8, expiry }`; `StaticProvider` impl; `StsProvider` stub returning `error.NotImplemented`.
- `sigv4.zig` — AWS SigV4 v4 signer. Input: method, canonical URI + query, headers, `Credentials`, region, service=`s3`, timestamp. Output: `Authorization`, `x-amz-date`, `x-amz-content-sha256 = UNSIGNED-PAYLOAD` (+ `x-amz-security-token` when a token is present). **No body hashing.** Core module; heavily unit-tested against known-answer vectors.
- `proxy.zig` — per-request lifecycle: `receiveHead` → read method / raw target / headers / body-reader → build backend URI → drop managed headers → sign → `client.request` → pump both bodies with `streamRemaining` → `respondStreaming` back.

## Data flow

```
app --(dummy sig, 127.0.0.1)--> proxy.receiveHead
  -> backend_uri = backend_endpoint + raw target
  -> sign(method, backend_uri, headers, creds, UNSIGNED-PAYLOAD)     # sigv4.zig
  -> client.request(method, backend_uri, {
        headers.host = .{ .override = backend_host },
        headers.authorization = .{ .override = signed_auth },
        headers.user_agent = .omit, headers.accept_encoding = .omit, # byte-exact passthrough
        extra_headers = [x-amz-* and other pass-through headers],
        redirect_behavior = .unhandled })
  -> req_body.streamRemaining(&out.writer)                           # O(1) pump up
  -> out.receiveHead
  -> respondStreaming(status, filtered_headers)                      # strip conn/te/cl
  -> resp_body.streamRemaining(&down.writer)                         # O(1) pump down
```

Header rule: on the outbound side strip `connection`, `transfer-encoding`, `content-length` (+ host/authorization/user-agent/accept-encoding/content-type) from pass-through and re-supply via typed fields; `content_length` carried via `out.transfer_encoding = .{ .content_length = N }`.

## Memory strategy under TigerStyle

Steady state is bounded, not literally zero-alloc (std.http.Client needs an allocator). One fixed-capacity arena is created at startup and **reset per request** — never grown. Connection read/write buffers and the sigv4 scratch are fixed `[N]u8` arrays. Any per-request `alloc` that could grow unbounded is a design error.

## Config (env)

| Var | Default | Meaning |
|---|---|---|
| `OSSPROXY_LISTEN` | `127.0.0.1:9000` | proxy listen addr |
| `OSSPROXY_BACKEND_ENDPOINT` | — (required) | e.g. `http://127.0.0.1:9001` |
| `OSSPROXY_REGION` | `us-east-1` | SigV4 region |
| `OSSPROXY_ACCESS_KEY` / `OSSPROXY_SECRET_KEY` | — | StaticProvider creds |
| `OSSPROXY_PATH_STYLE` | `true` | path-style addressing |

## Acceptance

**Functional** (Rust testcontainers): start MinIO; start the zig proxy subprocess (StaticProvider → MinIO); through the proxy via `aws-sdk-rust`:
- PUT then GET a small object → bytes identical, ETag matches.
- PUT a ~100MB object → GET → bytes identical; proxy RSS stays flat (streaming, not buffered).
- HEAD returns size/ETag; DELETE then GET → 404; ListObjectsV2 lists the key.

**Overhead**: same ops direct-to-MinIO vs through-proxy; report small-object p50/p99 latency delta and large-object throughput (MB/s) + proxy RSS. Target: near-zero added latency, throughput ≈ direct, RSS O(1) in object size.

## Build

- `zig build -Doptimize=ReleaseSafe` (assertions stay live).

## Risks

- **SigV4 canonical target must byte-match `std.Uri.writeToStream`** — resolved first (ticket 01).

## Tickets

See `.scratch/ossproxy/issues/`.
