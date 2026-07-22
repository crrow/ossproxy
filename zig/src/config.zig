//! Runtime configuration, loaded from environment variables at startup.
//!
//! The backend endpoint is split into the pieces the request path needs: `scheme`
//! and `host`/`port` build the outbound `std.Uri`, while `authority` ("host:port")
//! is what goes in the `Host` header and, crucially, what SigV4 signs — the two
//! must be identical or the backend rejects the signature.

const std = @import("std");
const credentials = @import("credentials.zig");

pub const Config = struct {
    listen_host: []const u8,
    listen_port: u16,
    backend_scheme: []const u8,
    backend_host: []const u8,
    backend_port: u16,
    backend_authority: []const u8,
    region: []const u8,
    provider: credentials.CredentialProvider,
};

pub const LoadError = error{
    MissingBackendEndpoint,
    MissingCredentials,
    InvalidBackendEndpoint,
    InvalidListenAddress,
    InvalidPort,
};

/// Load configuration from the process environment. Missing required values are
/// hard errors so the proxy fails fast at startup rather than at first request.
pub fn load_from_env(environ: *const std.process.Environ.Map) LoadError!Config {
    const listen = environ.get("OSSPROXY_LISTEN") orelse "127.0.0.1:9000";
    const endpoint = environ.get("OSSPROXY_BACKEND_ENDPOINT") orelse return error.MissingBackendEndpoint;
    const region = environ.get("OSSPROXY_REGION") orelse "us-east-1";
    const access_key = environ.get("OSSPROXY_ACCESS_KEY") orelse return error.MissingCredentials;
    const secret_key = environ.get("OSSPROXY_SECRET_KEY") orelse return error.MissingCredentials;

    const listen_parts = try parse_listen(listen);
    const backend = try parse_backend(endpoint);

    return .{
        .listen_host = listen_parts.host,
        .listen_port = listen_parts.port,
        .backend_scheme = backend.scheme,
        .backend_host = backend.host,
        .backend_port = backend.port,
        .backend_authority = backend.authority,
        .region = region,
        .provider = .{ .static = .{ .credentials = .{
            .access_key_id = access_key,
            .secret_access_key = secret_key,
        } } },
    };
}

const Backend = struct {
    scheme: []const u8,
    host: []const u8,
    port: u16,
    authority: []const u8,
};

/// Parse `scheme://host[:port]` into its pieces. `authority` keeps the explicit
/// `host:port` form when a port was given; `host`/`port` are always separated.
fn parse_backend(endpoint: []const u8) LoadError!Backend {
    const scheme_end = std.mem.indexOf(u8, endpoint, "://") orelse return error.InvalidBackendEndpoint;
    const scheme = endpoint[0..scheme_end];
    const is_https = std.mem.eql(u8, scheme, "https");
    if (!is_https and !std.mem.eql(u8, scheme, "http")) return error.InvalidBackendEndpoint;

    var authority = endpoint[scheme_end + 3 ..];
    if (std.mem.indexOfScalar(u8, authority, '/')) |slash| authority = authority[0..slash];
    if (authority.len == 0) return error.InvalidBackendEndpoint;

    var host = authority;
    var port: u16 = if (is_https) 443 else 80;
    if (std.mem.lastIndexOfScalar(u8, authority, ':')) |colon| {
        host = authority[0..colon];
        if (host.len == 0) return error.InvalidBackendEndpoint;
        port = std.fmt.parseInt(u16, authority[colon + 1 ..], 10) catch return error.InvalidPort;
    }
    return .{ .scheme = scheme, .host = host, .port = port, .authority = authority };
}

fn parse_listen(listen: []const u8) LoadError!struct { host: []const u8, port: u16 } {
    const colon = std.mem.lastIndexOfScalar(u8, listen, ':') orelse return error.InvalidListenAddress;
    const host = listen[0..colon];
    if (host.len == 0) return error.InvalidListenAddress;
    const port = std.fmt.parseInt(u16, listen[colon + 1 ..], 10) catch return error.InvalidPort;
    return .{ .host = host, .port = port };
}

test "parse_backend splits scheme, host, port, authority" {
    const b = try parse_backend("http://127.0.0.1:9001");
    try std.testing.expectEqualStrings("http", b.scheme);
    try std.testing.expectEqualStrings("127.0.0.1", b.host);
    try std.testing.expectEqual(@as(u16, 9001), b.port);
    try std.testing.expectEqualStrings("127.0.0.1:9001", b.authority);

    const d = try parse_backend("https://s3.example.com");
    try std.testing.expectEqualStrings("https", d.scheme);
    try std.testing.expectEqualStrings("s3.example.com", d.host);
    try std.testing.expectEqual(@as(u16, 443), d.port);
    try std.testing.expectEqualStrings("s3.example.com", d.authority);

    try std.testing.expectError(error.InvalidBackendEndpoint, parse_backend("127.0.0.1:9001"));
    try std.testing.expectError(error.InvalidBackendEndpoint, parse_backend("ftp://x"));
}

test "parse_listen splits host and port" {
    const l = try parse_listen("127.0.0.1:9000");
    try std.testing.expectEqualStrings("127.0.0.1", l.host);
    try std.testing.expectEqual(@as(u16, 9000), l.port);
    try std.testing.expectError(error.InvalidListenAddress, parse_listen("9000"));
}
