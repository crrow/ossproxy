# Memory-safety and backpressure model

Large object size is not an allocation dimension in OSSProxy. The proxy never aggregates object payload bytes; Pingora moves bounded chunks through bounded Tokio channels, while browser POST metadata has its own fixed cap. Total data-plane memory is instead proportional to admitted concurrency.

## Admission invariant

Two independent RAII semaphores fail fast and never queue:

1. `OSSPROXY_MAX_DOWNSTREAM_CONNECTIONS` defaults to 64. It is acquired before Pingora reads an HTTP request header, so slow headers, idle keepalive sessions, and active requests all consume a slot. When full, a newly accepted TCP connection is closed before HTTP parsing.
2. `OSSPROXY_MAX_IN_FLIGHT_REQUESTS` defaults to 32. It is acquired after header validation and held until Pingora completes logging. When full, the request receives HTTP 503 with S3 error code `SlowDown`, `Retry-After: 1`, and a closed downstream connection. Closing is intentional: draining an unaccepted multi-gigabyte request body would defeat load shedding.

The connection limit must be greater than or equal to the request limit; invalid configuration fails startup. RAII releases both permits on success, error, cancellation, timeout, or panic unwind.

## Per-request buffers

The ordinary REST path does not aggregate or clone body chunks. Pinned Pingora 0.8.1 uses 64 KiB HTTP/1 body readers, bounded channels with capacity four, and a 64 KiB retry buffer. These are framework copies, so the implementation is copy-bounded rather than strictly zero-copy. Accepted logical request headers default to a 64 KiB limit; Pingora also has its own 1 MiB parser hard limit.

Browser `multipart/form-data` POST is the deliberate exception. Authentication lives in form fields, so OSSProxy pre-reads only the fields before the final `file` part, rewrites the policy, and then resumes chunk streaming. `OSSPROXY_MAX_POST_FORM_METADATA_BYTES` caps that preamble at 64 KiB by default; the transient prepared chunk is bounded by that cap plus one Pingora input chunk. The original metadata allocation is released as soon as streaming begins. The object itself is never accumulated, and forms without a final `file` field, with oversized metadata, or without `Content-Length` are rejected before a Backend connection is opened.

Backend DNS resolution is also bounded: each lookup has a configurable timeout
and consumes at most 65 results while enforcing a 64-address maximum. Failed
refreshes retain the last usable immutable route snapshot.

Object length is deliberately not capped. A 1 TiB upload uses the same userspace pipeline capacity as a 1 MiB upload; it only holds permits and connections longer. Per-read downstream and Backend timeouts prevent stalled streams from retaining that capacity forever.

## Stress verification

`rust/ossproxy-server/tests/memory_stress.rs` runs four simultaneous 16 MiB uploads while the fake Backend stops reading, filling the proxy's backpressure path. It then submits 64 additional requests each declaring a 1 TiB body. Only four requests are admitted; all additional requests are rejected without body ingestion.

On the final 2026-07-22 Apple M3 Max verification run, the LTO release sidecar RSS changed from 10,305,536 bytes to 17,301,504 bytes: 6,995,968 bytes growth while 64 MiB of client payload was in flight. This includes browser POST support and the production HTTP/TLS STS adapter in the binary. The test fails if RSS growth exceeds 32 MiB and runs on both Linux (`/proc`) and macOS (`ps`). This is a regression guard, not a universal allocator or kernel guarantee.

Production still needs a Kubernetes memory limit. The admission settings must be chosen below that limit with room for the process baseline, TLS state, Backend pool, allocator fragmentation, DNS generations, metrics, and kernel socket buffers. Exported metrics include connection/request limits, active counts, high-water marks, and rejection totals so the limits can be tuned from observed workloads.
