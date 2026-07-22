# Build the proxy on Zig 0.16 std.http, not raw TCP

We build OSSProxy on `std.http.Server` + `std.http.Client` rather than hand-writing HTTP/1.1 over raw TCP. std.http gives the raw request-target, full header iteration, O(1)-memory streaming both directions (`reader.streamRemaining(writer)`), and automatic TLS to https backends — everything a streaming re-signing proxy needs — while keeping the Zig subproject at **zero third-party dependencies** (a TigerStyle requirement, see `zig/STYLE.md`).

## Considered Options

- **Raw TCP + hand-written HTTP/1.1** — rejected: reimplements chunked transfer-encoding, keep-alive, and TLS for no benefit, with more unsafe byte handling.

## Consequences

- The outbound request line is re-serialized by `std.Uri.writeToStream`, so our SigV4 canonical URI/query **must byte-match** its encoding. Verified as the first implementation task (see `.scratch/ossproxy/issues/01`); if it can't reproduce the exact target bytes, only request-line construction drops to hand-writing (via `Connection.writer()`) — the rest of the stack stays.
- `std.http.Client` requires an allocator and allocates per request. Under TigerStyle's static-allocation rule we bound this with a **fixed-capacity arena created at startup and reset per request**, never grown in steady state.
- Custom (non-standard) HTTP methods aren't representable in `http.Method`; all S3 verbs are, so this is a non-issue for S3.
