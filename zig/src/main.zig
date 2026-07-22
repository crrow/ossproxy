//! OSSProxy entrypoint: load config, build the libxev event loop, listen, and
//! accept connections into a fixed connection pool. Single-threaded, static
//! allocation (see `docs/adr/0003`).

const std = @import("std");
const xev = @import("event.zig").xev;
const config = @import("config.zig");
const credentials = @import("credentials.zig");
const connection = @import("connection.zig");

const log = std.log.scoped(.main);

// libxev does not set MSG_NOSIGNAL on sends, so a peer that vanishes mid-write
// would raise SIGPIPE and kill the process. Ignore it globally; the failed send
// surfaces as a normal write error instead. SIGPIPE=13, SIG_IGN=1 on Linux/Darwin.
extern "c" fn signal(sig: c_int, handler: usize) usize;
fn ignore_sigpipe() void {
    _ = signal(13, 1);
}

/// Ceiling on concurrent connections. Each slot statically embeds its buffers and
/// completions, so the pool bounds memory up front (TigerStyle). Excess accepts
/// pause until a slot frees.
const max_connections = 256;

const Server = struct {
    loop: xev.Loop,
    listener: xev.TCP,
    accept_c: xev.Completion = .{},
    reject_c: xev.Completion = .{},
    context: connection.Context = undefined,
    provider: credentials.CredentialProvider = undefined,
    accepting: bool = true,

    pool: [max_connections]connection.Connection = undefined,
    free: [max_connections]*connection.Connection = undefined,
    free_len: usize = 0,

    fn init_pool(self: *Server) void {
        self.free_len = max_connections;
        for (&self.pool, 0..) |*conn, i| self.free[i] = conn;
    }

    fn claim(self: *Server) ?*connection.Connection {
        if (self.free_len == 0) return null;
        self.free_len -= 1;
        return self.free[self.free_len];
    }

    fn release(ctx: *anyopaque, conn: *connection.Connection) void {
        const self: *Server = @ptrCast(@alignCast(ctx));
        std.debug.assert(self.free_len < max_connections);
        self.free[self.free_len] = conn;
        self.free_len += 1;
        if (!self.accepting) {
            self.accepting = true;
            self.arm_accept();
        }
    }

    fn arm_accept(self: *Server) void {
        self.listener.accept(&self.loop, &self.accept_c, Server, self, on_accept);
    }

    fn on_accept(
        self_opt: ?*Server,
        _: *xev.Loop,
        _: *xev.Completion,
        result: xev.AcceptError!xev.TCP,
    ) xev.CallbackAction {
        const self = self_opt.?;
        const client = result catch return .rearm;
        const conn = self.claim() orelse {
            // Pool exhausted: refuse this client and stop accepting until a slot
            // frees (release() re-arms accept). Only one reject is in flight since
            // we disarm immediately, so a single reject completion suffices.
            self.accepting = false;
            client.close(&self.loop, &self.reject_c, Server, self, on_reject_close);
            return .disarm;
        };
        conn.* = .{ .context = &self.context, .client = client };
        conn.start();
        return .rearm;
    }

    fn on_reject_close(
        _: ?*Server,
        _: *xev.Loop,
        _: *xev.Completion,
        _: xev.TCP,
        _: xev.CloseError!void,
    ) xev.CallbackAction {
        return .disarm;
    }
};

pub fn main(init: std.process.Init) !void {
    ignore_sigpipe();

    const cfg = config.load_from_env(init.environ_map) catch |err| {
        log.err("configuration error: {s} (need OSSPROXY_BACKEND_ENDPOINT, OSSPROXY_ACCESS_KEY, OSSPROXY_SECRET_KEY)", .{@errorName(err)});
        return err;
    };

    const listen_address = try std.Io.net.IpAddress.parse(cfg.listen_host, cfg.listen_port);
    const backend_address = try std.Io.net.IpAddress.parse(cfg.backend_host, cfg.backend_port);

    // The Server embeds the whole connection pool (~tens of MB of buffers), far
    // too large for the stack — allocate it once at startup from the gpa.
    const server = try init.gpa.create(Server);
    defer init.gpa.destroy(server);
    server.* = .{
        .loop = try xev.Loop.init(.{}),
        .listener = try xev.TCP.init(listen_address),
        .provider = cfg.provider,
    };
    defer server.loop.deinit();
    server.init_pool();
    server.context = .{
        .loop = &server.loop,
        .backend_address = backend_address,
        .backend_authority = cfg.backend_authority,
        .region = cfg.region,
        .provider = &server.provider,
        .release = Server.release,
        .release_ctx = server,
    };

    try server.listener.bind(listen_address);
    try server.listener.listen(128);
    log.info("ossproxy listening on {s}:{d} -> {s}://{s}", .{
        cfg.listen_host, cfg.listen_port, cfg.backend_scheme, cfg.backend_authority,
    });

    server.arm_accept();
    try server.loop.run(.until_done);
}
