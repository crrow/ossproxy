# 04 — PUT/HEAD/DELETE/LIST + large-object streaming + keep-alive

Status: partially-resolved
Blocked by: 03

## Goal

Extend the proxy from GET-only to the full verification set: PUT (streamed request body, known content-length, no re-hash), HEAD, DELETE, ListObjectsV2. Add the keep-alive accept loop so one connection serves many requests. Confirm O(1) memory on a large PUT/GET.

## Done when

- Through the proxy: PUT small + PUT ~100MB + GET (bytes identical, ETag from PUT response header), HEAD (size/ETag), DELETE then GET → 404, ListObjectsV2 lists the key — all by hand against local MinIO.
- Request body pumped with `streamRemaining`; proxy RSS stays flat across the 100MB PUT/GET (no whole-object buffering).
- Accept loop is bounded/explicit per TigerStyle; every error handled (no `catch unreachable` without an asserted reason).

## Answer (partial)

Via libxev (ADR-0003): all ops (PUT/HEAD/DELETE/LIST) + large-object **O(1)
streaming** done and validated (100 MB multipart, flat RSS). **Client keep-alive
is NOT done** — the proxy injects `Connection: close` per request; keep-alive is
tracked as a P0 item in `STATUS.md`. Backend keep-alive/pooling also deferred.
