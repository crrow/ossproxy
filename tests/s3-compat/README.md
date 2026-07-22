# S3 compatibility suite

Black-box conformance for the sidecar, built on [ceph/s3-tests](https://github.com/ceph/s3-tests).

The suite knows nothing about ossproxy's code. It runs the same S3 tests against
two endpoints and diffs the results:

- **backend** — the real store directly (e.g. MinIO on `:9000`)
- **proxy** — the same store through the sidecar (e.g. ossproxy on `:9001`)

The backend has its own gaps versus the Ceph test set; those show up in *both*
runs and cancel out. **A test that fails only through the proxy is a proxy bug.**

## Run it

```bash
# 1. a local backend (or bring your own — skip this and point at any S3 endpoint)
docker compose up -d minio

# 2. baseline: tests straight against the backend
./s3compat.sh run backend http://localhost:9000

# 3. start the sidecar in front of that same backend, listening on :9001
#    (once ossproxy is implemented)

# 4. candidate: the same tests through the sidecar
./s3compat.sh run proxy http://localhost:9001

# 5. what the sidecar broke
./s3compat.sh diff backend proxy
```

`run` writes `results/<name>.txt` (sorted failing test ids) and `results/<name>.log`
(full output). `diff` separates the explicitly configured sidecar
authentication-termination semantics from unexpected candidate-only failures;
it exits non-zero for every unexpected regression.

## Config

- **Credentials**: default to MinIO's `minioadmin` / `minioadmin`. Override with
  `ACCESS_KEY=… SECRET_KEY=… ./s3compat.sh run …`.
- **`localhost` endpoints** are rewritten to the docker host gateway automatically,
  so `http://localhost:9000` works from inside the runner container.
- **Test scope**: defaults to `s3tests/functional/test_s3.py` (boto3; 838 tests
  with the currently pinned revision).
  Change with `S3TEST_TARGET=… ` or pass extra pytest args via `PYTEST_ARGS='-k multipart'`.
  Exit-first/`--maxfail` options are rejected because they produce an incomplete
  failure set and can make a differential run falsely green.
- **Trust-boundary inventory**: `intentional-auth-termination-differences.txt`
  contains only tests whose invalid or missing caller credentials the loopback
  sidecar intentionally replaces with STS. It cannot hide a data-plane feature
  failure; every other candidate-only test fails the gate.

## Notes / limits

- The backend is driven with a single credential, so s3-tests' `main`/`alt`/`tenant`/
  `iam` users all map to it. Multi-user tests fail identically on both endpoints and
  cancel in the diff. If you want them to actually run, provision a distinct `alt`
  user on the backend and split the creds in `entrypoint.sh`.
- The sidecar deliberately does not preserve vendor-side tests for anonymous,
  malformed, or expired inbound credentials: loopback callers are authorized by
  the sidecar boundary and every outbound request uses the current STS generation.
- Browser-based `multipart/form-data` POST policies are supported. The proxy
  rewrites SigV2 or SigV4 authentication fields and policy conditions with the
  current STS generation, buffers at most the configured metadata prefix, and
  streams the final file part. Forms require `Content-Length` and a final `file`
  field. Ordinary S3 REST multipart upload APIs use the unchanged streaming path.
- `ceph/s3-tests` has no releases; the image is pinned to commit
  `5522d1c351f75bc00ae0f64f742f3f095f5939d9`. Update the pin deliberately and
  regenerate both baseline and candidate results together.
- The Python runner dependencies, Python base image, and optional MinIO backend
  image are pinned as well. Updating any of them requires regenerating both sides
  of the differential run.
- `results/` is git-ignored. Commit a baseline snapshot deliberately if you want CI
  to diff against it.

## Current differential

The 2026-07-22 local MinIO run collected all 838 tests against the Backend and
again through OSSProxy using a real MinIO STS session. The Backend failure set
contains 509 node ids and the proxy set contains 514. The differential contains
11 candidate-only ids, all in the narrow authentication-termination inventory,
and **zero unexpected regressions**. Six Backend failures also pass through the
proxy, so the raw failure-count difference is not itself the compatibility gate.

Of the earlier 21 browser-POST candidate-only failures, 17 functional and policy
behavior regressions are gone. The remaining four deliberately send a missing,
bad, or unknown form credential/signature; OSSProxy replaces those fields with
STS for the same reason it replaces invalid header and query authentication.
No browser upload or policy-condition failure is suppressed by the inventory.
