# OSSProxy — agent guide

A **sidecar S3 proxy**: presents an S3-compatible endpoint on loopback and forwards to a real
backend (MinIO / AWS S3 / Ceph RGW / Aliyun OSS), **re-signing** every request with backend
credentials it acquires at runtime. Glossary + invariants live in `CONTEXT.md` — use its terms.

## Layout

| Path | What |
|---|---|
| `rust/` | Cargo workspace (root `Cargo.toml`), 5 crates ↓ |
| `rust/ossproxy-core` | routing, `RouteLease`, SigV4 signing, operation tracking |
| `rust/ossproxy-credentials` | `CredentialProvider` seam (`StaticProvider`; `StsProvider` later) |
| `rust/ossproxy-proxy` | Pingora data plane (`OssProxyService`, `ProxySettings`) |
| `rust/ossproxy-server` | the binary; env → config in `ossproxy-server/src/config.rs` |
| `rust/ossproxy-bench` | criterion benches |
| `zig/` | Zig **0.16** subproject — style is TigerStyle, see `zig/STYLE.md` |
| `tests/s3-compat/` | black-box S3 conformance (ceph/s3-tests), backend-vs-proxy diff |
| `CONTEXT.md`, `docs/adr/` | domain glossary + decision records |
| `docs/agents/` | issue-tracker / triage / domain conventions |

## Build · test · run

**Rust** (workspace at repo root):
```bash
cargo build                       # or: cargo check
cargo test                        # workspace tests
cargo clippy --all-targets        # lints: unsafe=warn, clippy all+pedantic=warn
cargo fmt                         # rustfmt (edition 2024)
cargo bench -p ossproxy-bench
```
Run the sidecar (representative — `README` and `ossproxy-server/src/config.rs` are the source of truth for env vars):
```bash
OSSPROXY_CREDENTIAL_PROVIDER=static-dev \
OSSPROXY_BACKEND_ENDPOINT=http://localhost:9000 OSSPROXY_BACKEND_REGION=us-east-1 \
OSSPROXY_STATIC_ACCESS_KEY_ID=minioadmin OSSPROXY_STATIC_SECRET_ACCESS_KEY=minioadmin \
OSSPROXY_STATIC_SESSION_TOKEN=dev \
cargo run -p ossproxy-server
# data plane → 127.0.0.1:9001 (OSSPROXY_LISTEN); admin → 127.0.0.1:9002 (/live /ready /metrics)
```

**Zig** (`cd zig`, toolchain 0.16.0):
```bash
zig build        # build
zig build test   # tests (includes a fuzz target)
zig fmt src      # format
```

**S3 compatibility** (`cd tests/s3-compat`, needs Docker) — see its `README.md`:
```bash
docker compose up -d minio                          # local backend on :9000 (10G tmpfs cap)
./s3compat.sh run  backend http://localhost:9000    # baseline
./s3compat.sh run  proxy   http://localhost:9001    # through the sidecar
./s3compat.sh diff backend proxy                    # proxy-introduced failures = bugs
```

## Conventions

- **Zig** → TigerStyle in full (`zig/STYLE.md`): `ReleaseSafe`, static allocation, ≤70-line fns,
  ≥2 asserts/fn, 100-col, `zig fmt` mandatory.
- **Rust** → edition 2024, rust 1.97, workspace lints (`unsafe_code=warn`, clippy all+pedantic).
- **Domain vocab** → use the terms in `CONTEXT.md` (Backend, Re-sign, CredentialProvider, …);
  don't drift to synonyms it lists under _Avoid_.
- **Issues / specs** → local markdown under `.scratch/<feature-slug>/` (`docs/agents/issue-tracker.md`).
- **ADRs** → if your change contradicts one in `docs/adr/`, surface it, don't silently override.

## Gotchas

- **Zig 0.16 is bleeding-edge** — new `std.Io`, unmanaged `ArrayList`, `std.process.Init`. APIs differ
  from 0.13/0.14 tutorials; check `ziglang.org/documentation/0.16` not blog posts.
- **Pingora pinned `=0.8.1`** and is **not** strictly zero-copy — see `docs/research/pingora.md` before
  claiming zero-copy. `max_retries=1` on purpose (replaying a partial upload can duplicate a write).
- The server **requires** backend endpoint + credentials via `OSSPROXY_*` env; missing → clean exit
  with a descriptive error.
- **Auto-format hook**: `.rs`/`.zig` files are `rustfmt`/`zig fmt`'d automatically on edit (see
  `.claude/settings.json`). A Stop hook advises if anything is left unformatted.

## Agent skills

- **Issue tracker** — `.scratch/<feature-slug>/`. See `docs/agents/issue-tracker.md`.
- **Triage labels** — `needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`.
  See `docs/agents/triage-labels.md`.
- **Domain docs** — `CONTEXT.md` + `docs/adr/`. See `docs/agents/domain.md`.
- **Zig style** — TigerStyle. See `zig/STYLE.md`.
