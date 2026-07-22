//! OSSProxy library root: re-exports the modules and aggregates their tests.
const std = @import("std");

pub const sigv4 = @import("sigv4.zig");
pub const credentials = @import("credentials.zig");
pub const config = @import("config.zig");
pub const httpx = @import("httpx.zig");

test {
    _ = sigv4;
    _ = credentials;
    _ = config;
    _ = httpx;
}

test "libxev module is importable and targets this toolchain" {
    const xev = @import("xev");
    _ = xev.Loop;
    _ = xev.Completion;
    _ = xev.TCP;
}
