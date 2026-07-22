# Data plane on libxev (pure-Zig event loop), not std.Io, not hand-rolled

The data plane runs on **libxev** (mitchellh/libxev) — a cross-platform, completion-based event loop that selects io_uring/epoll on Linux and kqueue on macOS — with a single-threaded, static-allocation, per-connection state machine. This **supersedes ADR-0002**'s use of `std.http`.

## Considered Options

- **std.Io async** — Zig 0.16.0 ships no working evented backend (`Uring`/`Kqueue`/`Dispatch` all fail to compile). Only the `Threaded` thread pool builds.
- **Bounded `Threaded` thread pool** — works and streams (validated: 100 MB with flat RSS), bounded — but thread-per-task, not event-loop multiplexing.
- **io_uring (raw, TigerBeetle-style)** — overkill for a pure network proxy: no disk I/O to overlap, and it needs kernel ≥ 5.11.
- **Hand-rolled epoll/kqueue reactor** — true multiplexing and zero-dependency, but reimplements a cross-platform event loop from scratch (large, error-prone; a partial kqueue attempt was dropped for this).
- **zap (facil.io)** — evented and builds on 0.16, but **buffers** request/response bodies (no O(1) streaming for large objects — conflicts with the low-overhead goal) and pulls a large **C** dependency.
- **libxev (chosen)** — a mature (used by Ghostty), **pure-Zig**, cross-platform event loop that explicitly targets Zig 0.16.0 (`minimum_zig_version = "0.16.0"`). Gives true multiplexing (io_uring/epoll/kqueue) without hand-rolling the reactor; **caller-owned buffers preserve O(1) streaming**; pure Zig keeps us close to TigerStyle. The one sanctioned third-party dependency.

## Consequences

- **One** third-party dependency (libxev), amending `zig/STYLE.md`'s zero-dep rule. It is pure Zig, high-quality, and pinned by tarball hash in `build.zig.zon`.
- No `std.http.Server` / `std.http.Client` (built on the broken std.Io). HTTP/1.1 is parsed by hand on fixed buffers (reusing the pure `std.http.HeadParser` / `ChunkParser`); the proxy is a completion-driven per-connection state machine pairing a client TCP and a backend TCP.
- Single-threaded event loop → **no locks** (the credential provider needs no mutex).
- `sigv4.zig`, `config.zig`, `credentials.zig` are unchanged and unit-tested; the state machine is tested against a real backend.

## Update: force epoll on Linux, not io_uring

libxev defaults to io_uring on Linux, but **io_uring is fatal in containers**: Docker's default seccomp profile (and gVisor, and many k8s policies) block the `io_uring_*` syscalls, so the loop fails with `EPERM` at startup — verified, the io_uring build crashes on boot inside an Alpine container while the epoll build runs cleanly. Since the sidecar ships as a Linux container, `src/event.zig` selects `libxev.Epoll` on Linux (`libxev.Kqueue` on macOS/BSD). Both are readiness reactors with the same libxev API. Validated end-to-end (auth'd S3 incl. 100 MB concurrent multipart) in a container.
