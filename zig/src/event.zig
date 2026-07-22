//! Selects the libxev backend. We force **epoll** on Linux rather than libxev's
//! default io_uring: io_uring syscalls are commonly blocked by container seccomp
//! profiles (Docker's default, gVisor, many k8s policies) and fail with EPERM at
//! startup — fatal for a sidecar. epoll is universally allowed. On macOS/BSD we
//! use kqueue. Both are readiness reactors with the same libxev API. See ADR-0003.

const builtin = @import("builtin");
const libxev = @import("xev");

pub const xev = switch (builtin.os.tag) {
    .linux => libxev.Epoll,
    .macos, .ios, .tvos, .watchos, .visionos, .freebsd, .netbsd, .openbsd, .dragonfly => libxev.Kqueue,
    else => @compileError("no supported libxev backend for this target"),
};
