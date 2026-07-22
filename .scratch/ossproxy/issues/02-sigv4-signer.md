# 02 — sigv4.zig signer (UNSIGNED-PAYLOAD, session token)

Status: resolved
Blocked by: 01

## Goal

Implement `zig/src/sigv4.zig`: AWS Signature Version 4 for service `s3`, using `std.crypto` only (no third-party). Sign with `x-amz-content-sha256 = UNSIGNED-PAYLOAD` — never hash the body. Include `x-amz-security-token` in the canonical + signed headers when the credential carries a session token.

## Done when

- Given method, backend URI, headers, `Credentials`, region, and a fixed timestamp, produces `Authorization`, `x-amz-date`, `x-amz-content-sha256`, and (conditionally) `x-amz-security-token`.
- Unit tests pass against **known-answer vectors** (AWS SigV4 test suite / a captured MinIO request), including one with a session token and one with a tricky key (from ticket 01's table).
- TigerStyle: ≥2 assertions/function, functions ≤70 lines, fixed scratch buffers, explicit `u32/u64`, tests in-file with `std.testing.allocator`.

## Answer

Implemented in `zig/src/sigv4.zig`: `derive_signing_key`, `sign` (UNSIGNED-PAYLOAD, optional `x-amz-security-token`), `build_canonical_query`, `to_hex_lower`. `std.crypto` only; no third-party.

**Validated three ways:** (1) `derive_signing_key` against AWS's documented key example; (2) `sign` against KAT vectors A (plain GET) + B (tricky query + session token); (3) both **cross-validated byte-for-byte against botocore `S3SigV4Auth`** (installed to scratchpad).

**Correctness fix found by the cross-check:** the canonical query must be **as-is** (split wire params, sort, rejoin — no decode/re-encode). The initial decode+re-encode diverged on `~`/`+` (e.g. `%7E` → `~`) and would 403 against S3. The `~`/`+` case is now pinned by a test. `zig build test`: 9/9.

Ultimate oracle (a real MinIO accepting the signature) lands in tickets 03/05.
