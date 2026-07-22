# ADR 0004: bounded browser POST-policy re-signing

## Status

Accepted, 2026-07-22.

## Context

An S3 browser upload puts its vendor access key, policy, session token, and
signature inside `multipart/form-data`, not in the HTTP `Authorization` header.
Passing those fields through would violate OSSProxy's temporary-STS credential
model. Buffering the complete form would make object size an allocation dimension
and is therefore unacceptable for a sidecar.

Strict S3 implementations also require a correct `Content-Length` for this API.
Changing the policy and authentication fields changes the multipart byte length,
so transforming chunks only after Backend headers have been sent is too late.

## Decision

For bucket-level browser POST requests, OSSProxy:

1. requires a valid `Content-Length` and bounded multipart boundary;
2. acquires normal request admission and one immutable STS snapshot;
3. pre-reads at most `OSSPROXY_MAX_POST_FORM_METADATA_BYTES` before the final
   `file` field (64 KiB by default, with at most one additional input chunk);
4. decodes the base64 JSON policy, preserves its expiration and all non-auth
   conditions, replaces only SigV2/SigV4 authentication conditions and fields,
   and signs it with that STS snapshot;
5. computes the exact new `Content-Length`, seeds the transformed prefix into
   Pingora's bounded request buffer, and streams every remaining file byte through
   the normal backpressured body path.

The `file` field must be last, matching the S3 browser POST contract. Malformed,
oversized, or incomplete forms fail before contacting the vendor. The STS secret
is never written into the form; only access key, credential scope, session token,
and signature are emitted.

## Pingora integration

Pingora 0.8.1 exposes request retry buffering internally but has no public method
to seed bytes consumed before upstream headers. The workspace therefore vendors
the pinned `pingora-core` crate and adds a small `seed_retry_buffer(Bytes)` API for
HTTP/1 and HTTP/2 sessions. Capacity remains bounded by the existing 64 KiB floor
or the already-validated prepared prefix length. No retry or whole-body replay is
enabled.

## Consequences

Object size still does not affect userspace buffer size. Browser POST pays a
one-time bounded metadata parse/rewrite; ordinary S3 requests add only the
content-type classification check and keep their existing hot path. SigV2 uses
HMAC-SHA1 only for compatibility with legacy POST forms; SigV4 remains the modern
default.
