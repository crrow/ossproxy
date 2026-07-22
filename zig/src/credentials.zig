//! Credential providers — the seam that yields the proxy's current backend
//! credentials (see `docs/adr/0001-resign-credential-model.md`).
//!
//! `StaticProvider` serves fixed credentials (local/dev/testing). `StsProvider`
//! runs the refresh engine — cache short-lived STS credentials and re-acquire
//! them before expiry — over a pluggable `Transport`. The concrete api-server
//! transport adapter awaits its wire/auth contract; the engine and its seam are
//! implemented and tested here with an injectable clock and transport.

const std = @import("std");
const sigv4 = @import("sigv4.zig");

pub const Credentials = sigv4.Credentials;

/// Upper bound on any single credential field (access key / secret / token).
/// STS session tokens are the long one (~a few hundred bytes); 2 KiB is ample.
pub const credential_field_bytes_max = 2048;

pub const AcquireError = error{ Unavailable, InvalidResponse, CredentialTooLong };

/// Credentials as returned by the api-server, plus their lifetime in seconds.
pub const Acquired = struct {
    access_key_id: []const u8,
    secret_access_key: []const u8,
    session_token: []const u8,
    ttl_seconds: u32,
};

/// The pluggable api-server adapter. `acquire` performs one credential-acquisition
/// round-trip; the returned slices need only stay valid until `StsProvider` copies
/// them into its own storage.
pub const Transport = struct {
    context: *anyopaque,
    acquire: *const fn (context: *anyopaque) AcquireError!Acquired,
};

/// Fixed credentials from env/flags. Cannot fail and never expires.
pub const StaticProvider = struct {
    credentials: Credentials,

    pub fn fetch(self: *const StaticProvider) Credentials {
        std.debug.assert(self.credentials.access_key_id.len > 0);
        std.debug.assert(self.credentials.secret_access_key.len > 0);
        return self.credentials;
    }
};

/// STS refresh engine: caches acquired credentials and re-acquires them once the
/// clock passes `expires_at_ns - refresh_margin_ns`. All credential bytes live in
/// fixed inline storage — no allocation in steady state (TigerStyle).
pub const StsProvider = struct {
    transport: Transport,
    refresh_margin_ns: i128,

    access_key_buf: [credential_field_bytes_max]u8 = undefined,
    secret_key_buf: [credential_field_bytes_max]u8 = undefined,
    session_token_buf: [credential_field_bytes_max]u8 = undefined,
    access_key_len: usize = 0,
    secret_key_len: usize = 0,
    session_token_len: usize = 0,
    expires_at_ns: i128 = 0,
    loaded: bool = false,

    /// Return currently-valid credentials for `now_ns` (nanoseconds on the same
    /// clock the caller will keep using), acquiring fresh ones through the
    /// transport when the cache is empty or within the refresh margin of expiry.
    pub fn fetch(self: *StsProvider, now_ns: i128) AcquireError!Credentials {
        std.debug.assert(self.refresh_margin_ns >= 0);
        if (self.loaded and now_ns < self.expires_at_ns - self.refresh_margin_ns) {
            return self.current();
        }
        try self.refresh(now_ns);
        std.debug.assert(self.loaded);
        return self.current();
    }

    fn refresh(self: *StsProvider, now_ns: i128) AcquireError!void {
        const acquired = try self.transport.acquire(self.transport.context);
        if (acquired.access_key_id.len == 0 or acquired.secret_access_key.len == 0 or
            acquired.session_token.len == 0) return error.InvalidResponse;
        if (acquired.access_key_id.len > credential_field_bytes_max or
            acquired.secret_access_key.len > credential_field_bytes_max or
            acquired.session_token.len > credential_field_bytes_max) return error.CredentialTooLong;

        @memcpy(self.access_key_buf[0..acquired.access_key_id.len], acquired.access_key_id);
        @memcpy(self.secret_key_buf[0..acquired.secret_access_key.len], acquired.secret_access_key);
        @memcpy(self.session_token_buf[0..acquired.session_token.len], acquired.session_token);
        self.access_key_len = acquired.access_key_id.len;
        self.secret_key_len = acquired.secret_access_key.len;
        self.session_token_len = acquired.session_token.len;
        self.expires_at_ns = now_ns + @as(i128, acquired.ttl_seconds) * std.time.ns_per_s;
        self.loaded = true;
        std.debug.assert(self.expires_at_ns >= now_ns);
    }

    fn current(self: *const StsProvider) Credentials {
        std.debug.assert(self.loaded);
        std.debug.assert(self.access_key_len > 0 and self.secret_key_len > 0);
        return .{
            .access_key_id = self.access_key_buf[0..self.access_key_len],
            .secret_access_key = self.secret_key_buf[0..self.secret_key_len],
            .session_token = self.session_token_buf[0..self.session_token_len],
        };
    }
};

/// The credential seam the proxy holds. One tagged union so the request path is
/// branch-free at the type level and each provider keeps its own storage.
pub const CredentialProvider = union(enum) {
    static: StaticProvider,
    sts: StsProvider,

    pub fn fetch(self: *CredentialProvider, now_ns: i128) AcquireError!Credentials {
        return switch (self.*) {
            .static => |*provider| provider.fetch(),
            .sts => |*provider| provider.fetch(now_ns),
        };
    }
};

test "StaticProvider returns its fixed credentials" {
    var provider: CredentialProvider = .{ .static = .{ .credentials = .{
        .access_key_id = "AKID",
        .secret_access_key = "SECRET",
    } } };
    const got = try provider.fetch(0);
    try std.testing.expectEqualStrings("AKID", got.access_key_id);
    try std.testing.expectEqualStrings("SECRET", got.secret_access_key);
    try std.testing.expectEqual(@as(?[]const u8, null), got.session_token);
}

// A fake transport that counts acquisitions and hands out numbered credentials,
// so tests can prove exactly when the engine re-acquires.
const FakeTransport = struct {
    calls: u32 = 0,
    ttl_seconds: u32 = 3600,
    fail: bool = false,
    key_storage: [16]u8 = undefined,

    fn acquire(context: *anyopaque) AcquireError!Acquired {
        const self: *FakeTransport = @ptrCast(@alignCast(context));
        if (self.fail) return error.Unavailable;
        self.calls += 1;
        const key = std.fmt.bufPrint(&self.key_storage, "AKID-{d}", .{self.calls}) catch unreachable;
        return .{
            .access_key_id = key,
            .secret_access_key = "SECRET",
            .session_token = "TOKEN",
            .ttl_seconds = self.ttl_seconds,
        };
    }

    fn transport(self: *FakeTransport) Transport {
        return .{ .context = self, .acquire = FakeTransport.acquire };
    }
};

test "StsProvider acquires once, then serves from cache until the refresh margin" {
    var fake: FakeTransport = .{ .ttl_seconds = 100 };
    var sts: StsProvider = .{
        .transport = fake.transport(),
        .refresh_margin_ns = 10 * std.time.ns_per_s,
    };

    // First fetch acquires; expiry = 0 + 100s, refresh window opens at 90s.
    const first = try sts.fetch(0);
    try std.testing.expectEqualStrings("AKID-1", first.access_key_id);
    try std.testing.expectEqualStrings("TOKEN", first.session_token.?);
    try std.testing.expectEqual(@as(u32, 1), fake.calls);

    // Still outside the margin → cached, no new acquisition.
    _ = try sts.fetch(50 * std.time.ns_per_s);
    try std.testing.expectEqual(@as(u32, 1), fake.calls);

    // Inside the margin (>= 90s) → re-acquire.
    const refreshed = try sts.fetch(95 * std.time.ns_per_s);
    try std.testing.expectEqualStrings("AKID-2", refreshed.access_key_id);
    try std.testing.expectEqual(@as(u32, 2), fake.calls);
}

test "StsProvider propagates transport failure" {
    var fake: FakeTransport = .{ .fail = true };
    var sts: StsProvider = .{ .transport = fake.transport(), .refresh_margin_ns = 0 };
    try std.testing.expectError(error.Unavailable, sts.fetch(0));
}
