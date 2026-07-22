# Dependency policy

`Cargo.lock` is checked in and all build/test commands use `--locked`. Run the
complete dependency gate with:

```sh
cargo deny check
```

The policy denies unknown registries, Git dependencies, wildcard requirements,
unapproved licenses, and unacknowledged RustSec advisories. `deny.toml` contains
three narrow Pingora 0.8.1 waivers:

- `protobuf 2.28.0` is pulled in by Pingora's Prometheus 0.13 dependency. The
  advisory affects decoding unknown protobuf fields; OSSProxy exposes only its
  own text metrics endpoint and neither OSSProxy nor Pingora's text encoder
  decodes protobuf input. Cloudflare tracks the dependency upgrade in
  `cloudflare/pingora#878`.
- `derivative` is an unmaintained build-time proc macro used by Pingora.
- `daemonize` is an unmaintained unconditional Unix dependency. OSSProxy always
  runs in the foreground as a container process and never enables Pingora's
  daemon mode.

These are reviewed exceptions, not hidden findings. Remove each waiver as soon
as an API-compatible Pingora release removes the dependency path.

## Pingora patch

The workspace pins and vendors `pingora-core 0.8.1` through `[patch.crates-io]`.
The local delta adds one bounded API for seeding the existing HTTP/1 or HTTP/2
retry buffer with browser-POST metadata already consumed before the Backend
headers are emitted. This lets OSSProxy calculate and send an exact rewritten
`Content-Length`; the remaining file still follows Pingora's normal streaming
path. The buffer capacity is `max(64 KiB, prepared metadata length)`, and the
caller enforces the configurable metadata limit before invoking it. The vendored
crate retains Cloudflare's Apache-2.0 license and is covered by the same locked
build, Clippy, test, and `cargo deny` gates as the rest of the workspace.
