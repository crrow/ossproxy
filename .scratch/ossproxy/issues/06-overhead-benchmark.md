# 06 — Overhead benchmark (direct vs through-proxy)

Status: ready-for-agent
Blocked by: 05

## Goal

Quantify the "~zero overhead" claim (the sidecar shares a pod with the app). Compare the same workload direct-to-MinIO vs through the proxy, over loopback.

## Done when

- Small-object GET/PUT: report added p50/p99 latency (proxy − direct).
- Large-object GET/PUT: report throughput (MB/s) direct vs proxy, and proxy peak RSS.
- Results written to `.scratch/ossproxy/benchmark.md` with the target restated (near-zero added latency, throughput ≈ direct, RSS O(1) in object size) and pass/fail against it.
- Note whether UDS transport is worth pursuing as a follow-up based on the measured loopback-TCP overhead.
