# 03 — First tracer bullet: forward a GET object end-to-end

Status: resolved
Blocked by: 02

## Goal

Thinnest end-to-end slice: `config.zig` (env → `Config`), `credentials.zig` (`CredentialProvider` + `StaticProvider`, `StsProvider` stub), `proxy.zig` (single-request forward), `main.zig` (startup arena + `std.http.Client` + one-shot accept). Re-sign with `StaticProvider` creds and forward a `GET /bucket/key` to a real backend, streaming the response body back.

## Done when

- With a locally-running MinIO (manual `docker run` for now) holding one object, `curl` through the proxy returns the exact object bytes and a 200.
- Managed headers handled per spec (host/authorization override, accept-encoding omit, strip conn/te/cl on the way back).
- Arena is reset per request; connection buffers are fixed-size. Builds `-Doptimize=ReleaseSafe`.

## Answer

Achieved, but on the **libxev** event loop, not `std.http` (ADR-0002 → ADR-0003).
End-to-end GET (and all other S3 ops) re-signed and forwarded to real MinIO,
validated on macOS/kqueue and Linux/epoll. See `STATUS.md`.
