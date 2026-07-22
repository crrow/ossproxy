# Re-signing forwarding model with a runtime credential seam

OSSProxy is a **re-signing** proxy: it ignores the client's inbound SigV4 entirely and re-signs every outbound request itself with backend credentials, signing with `UNSIGNED-PAYLOAD` so request bodies stream through without being hashed or buffered. Credentials are not static config — they come from a `CredentialProvider` seam. In production a `StsProvider` acquires short-lived STS credentials (access key + secret + session token) from an api-server and refreshes them before expiry, adding `x-amz-security-token` to signed requests.

## Considered Options

- **Transparent passthrough** (forward the client's signature untouched) — rejected: the signature binds the backend host/region, so the backend can't be swapped, defeating the vendor-abstraction goal.
- **Verify + re-sign** (authenticate the client too) — rejected for now: extra HMAC verify per request plus app-side credential provisioning, unneeded for a localhost sidecar.

## Consequences

- The signer must be independent of credential source (static vs STS) and always support an optional session token.
- The production binary uses the bounded `sts-http` adapter and supervises refresh as a Pingora background service. `static-dev` remains available only for local integration and benchmarks.
