# 01 — Verify SigV4 canonical target matches std.Uri.writeToStream

Status: resolved
Blocked by: —

## Goal

De-risk ADR-0002: the outbound request line is re-serialized by `std.Uri.writeToStream`. Confirm we can produce a SigV4 canonical URI + query string that byte-matches what the client actually sends on the wire, for realistic S3 keys (spaces, unicode, `/`, `+`, `=`, `~`, already-percent-encoded segments) and query params (list-type=2, prefix, continuation-token, delimiter).

## Done when

- A Zig test builds a `std.Uri` from a raw S3 request-target, captures `writeToStream(.{ .path = true, .query = true })` output, and asserts our `sigv4` canonical-URI/canonical-query producer emits the identical bytes for a table of tricky keys/queries.
- Verdict recorded in the ticket: either "std.Uri passthrough is byte-exact, std.http covers the whole stack" OR "request-line must be hand-written via Connection.writer() — scope note added to ticket 03".

## Answer

**Verdict: std.Uri passthrough is byte-exact — std.http covers the whole stack, no hand-written request line.**

`std.Uri.Component` is `union(enum){ raw, percent_encoded }` (Uri.zig:48). `formatPath` (Uri.zig:140) and `formatQuery` (Uri.zig:147) both emit `.percent_encoded` bytes via a plain `writeAll` — no re-encode, no decode. `writeToStream` with `.{ .path=true, .query=true }` writes `path` then `'?' ++ query` (Uri.zig:316-324), which is exactly what `std.http.Client` uses for the request line.

**Recipe for proxy.zig:** carry the app's raw target path/query as `.percent_encoded` components on a hand-built `std.Uri` (scheme/host/port from the backend endpoint). The wire request-line bytes then equal the app's original target bytes, and — since S3 SigV4 does not re-escape the canonical URI (`DisableURIPathEscaping`, matching `vendor/data/proxy/backend/s3.go`) — the canonical URI we sign is those same bytes. Canonical query is derived from the same bytes by the SigV4 rules (ticket 02); the server re-derives it identically, so wire ordering is irrelevant.

Pinned by the test `std.Uri percent_encoded path/query pass through byte-exact` in `zig/src/sigv4.zig` (passes: `zig build test`, 5/5).

