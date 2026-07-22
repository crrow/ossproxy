# OSSProxy

A sidecar S3 proxy that shields the business container from OSS-vendor differences and (later) tracks every S3 operation. It re-signs each request with backend credentials it acquires at runtime.

## Language

**OSSProxy**:
The proxy itself — a sidecar process presenting an S3-compatible endpoint on loopback and forwarding to a real backend.
_Avoid_: gateway, s3-gateway

**Sidecar**:
The deployment shape — OSSProxy runs in the same Kubernetes pod as the business container and is reached over loopback (127.0.0.1), so it must add ~zero overhead.
_Avoid_: standalone service

**Backend**:
The real S3-compatible object store OSSProxy forwards to (MinIO, AWS S3, Ceph RGW, Aliyun OSS). One S3-compatible HTTP+SigV4 path covers all of them.
_Avoid_: vendor, upstream, origin

**Re-sign**:
The forwarding model — OSSProxy ignores the client's SigV4 and re-signs each outbound request itself using backend credentials. This is what makes the backend swappable.
_Avoid_: passthrough, proxy-sign

**CredentialProvider**:
The seam that yields OSSProxy's current backend credentials `{access_key, secret_key, session_token?, expiry}`. The signer reads from it and never hard-codes credentials.
_Avoid_: cred store, keychain

**StaticProvider**:
A CredentialProvider backed by fixed credentials from env/flags. Used for local, dev, and testing.

**StsProvider**:
A CredentialProvider that acquires short-lived STS credentials (access key + secret + session token) from an api-server at runtime and refreshes them before expiry. The production refresh engine is implemented; the concrete api-server transport adapter awaits its wire/auth contract.
