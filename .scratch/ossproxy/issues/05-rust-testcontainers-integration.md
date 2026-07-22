# 05 — Rust testcontainers integration test

Status: ready-for-agent
Blocked by: 04

## Goal

Automate ticket 04's manual verification in the `rust/` subproject (uses the existing `Cargo.toml` workspace). A Rust integration test starts MinIO via `testcontainers`, spawns the built zig proxy binary as a subprocess (StaticProvider → the MinIO container), and drives it with `aws-sdk-rust` pointed at the proxy endpoint.

## Done when

- One `cargo test` spins MinIO + proxy and asserts: PUT/GET small round-trip (bytes + ETag), PUT/GET ~100MB round-trip (bytes), HEAD, DELETE→404, ListObjectsV2.
- Containers and the proxy subprocess are torn down on completion (incl. on failure).
- The proxy binary path is discovered from `zig build` output; test skips with a clear message if the binary isn't built.
