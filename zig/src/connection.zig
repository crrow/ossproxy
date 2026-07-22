//! Per-connection proxy state machine on the libxev event loop (see ADR-0003).
//!
//! Flow: accept a client and, in parallel, connect to the backend while reading
//! the client's HTTP request head. Once the head is parsed and the backend is
//! connected, re-sign the request (SigV4, backend credentials) and send a
//! rewritten head to the backend; from there both directions are a full-duplex
//! byte pump with fixed per-direction buffers (O(1) memory) and backpressure. The
//! response is forwarded verbatim. `Connection: close` is injected so the backend
//! closes after responding, giving clean EOF-delimited teardown.
//!
//! Lifetime: every op has its own completion (no reuse races); a `pending`
//! in-flight-op count gates release back into the pool, so no callback ever fires
//! on a freed/recycled connection.

const std = @import("std");
const xev = @import("event.zig").xev;
const sigv4 = @import("sigv4.zig");
const credentials = @import("credentials.zig");
const httpx = @import("httpx.zig");

const log = std.log.scoped(.conn);

pub const head_buffer_bytes = 16 * 1024;
pub const head_out_buffer_bytes = 32 * 1024;
pub const pump_buffer_bytes = 64 * 1024;
const authorization_buffer_bytes = 4096;

/// Close a connection that has transferred no bytes for this long. Bounds how
/// long a stuck or slow-loris peer can hold a pool slot.
const idle_timeout_ms = 30_000;

// Request headers we set ourselves (signed) or that are hop-by-hop; never
// forwarded verbatim. Everything else (content-length, content-type, transfer-
// encoding, expect, range, x-amz-meta-*, x-amz-copy-source, if-*, …) is kept.
const managed_request_headers = [_][]const u8{
    "host",                 "authorization", "x-amz-date",       "x-amz-content-sha256",
    "x-amz-security-token", "connection",    "proxy-connection", "keep-alive",
};

pub const Context = struct {
    loop: *xev.Loop,
    backend_address: std.Io.net.IpAddress,
    backend_authority: []const u8,
    region: []const u8,
    provider: *credentials.CredentialProvider,
    release: *const fn (ctx: *anyopaque, conn: *Connection) void,
    release_ctx: *anyopaque,
};

pub const Connection = struct {
    context: *const Context,
    client: xev.TCP,
    backend: xev.TCP = undefined,

    // Request-head phase.
    head_buf: [head_buffer_bytes]u8 = undefined,
    head_len: usize = 0,
    head_parser: std.http.HeadParser = .{},
    head_out: [head_out_buffer_bytes]u8 = undefined,
    head_out_len: usize = 0,
    head_ready: bool = false,
    backend_ready: bool = false,

    // Pump phase.
    c2b_buf: [pump_buffer_bytes]u8 = undefined,
    b2c_buf: [pump_buffer_bytes]u8 = undefined,

    connect_c: xev.Completion = .{},
    head_read_c: xev.Completion = .{},
    client_read_c: xev.Completion = .{},
    backend_read_c: xev.Completion = .{},
    c2b_queue: xev.WriteQueue = .{},
    c2b_req: xev.WriteRequest = .{ .full_write_buffer = .{ .slice = "" } },
    b2c_queue: xev.WriteQueue = .{},
    b2c_req: xev.WriteRequest = .{ .full_write_buffer = .{ .slice = "" } },
    head_write_req: xev.WriteRequest = .{ .full_write_buffer = .{ .slice = "" } },
    head_write_queue: xev.WriteQueue = .{},
    shutdown_c: xev.Completion = .{},
    client_close_c: xev.Completion = .{},
    backend_close_c: xev.Completion = .{},

    idle_timer: xev.Timer = undefined,
    idle_timer_c: xev.Completion = .{},
    idle_reset_c: xev.Completion = .{},
    idle_cancel_c: xev.Completion = .{},
    timer_armed: bool = false,

    pending: u32 = 0,
    client_eof: bool = false,
    backend_eof: bool = false,
    backend_valid: bool = false,
    closing: bool = false,

    /// Begin: connect to the backend and read the request head, concurrently.
    pub fn start(self: *Connection) void {
        const loop = self.context.loop;
        self.idle_timer = xev.Timer.init() catch unreachable; // stateless; never fails
        self.arm_timer(loop);
        const addr = self.context.backend_address;
        self.backend = xev.TCP.init(addr) catch {
            self.teardown();
            return;
        };
        self.backend_valid = true;
        self.pending += 1;
        self.backend.connect(loop, &self.connect_c, addr, Connection, self, on_backend_connect);
        self.pending += 1;
        self.client.read(loop, &self.head_read_c, .{ .slice = self.head_buf[self.head_len..] }, Connection, self, on_head_read);
    }

    fn arm_timer(self: *Connection, loop: *xev.Loop) void {
        self.pending += 1;
        self.timer_armed = true;
        self.idle_timer.run(loop, &self.idle_timer_c, idle_timeout_ms, Connection, self, on_idle);
    }

    /// Slide the idle deadline forward on activity. Reset (not re-arm-in-callback)
    /// keeps a single timer completion in flight and avoids resubmitting it while
    /// it is still active.
    fn bump_timer(self: *Connection, loop: *xev.Loop) void {
        if (!self.timer_armed) return;
        self.idle_timer.reset(loop, &self.idle_timer_c, &self.idle_reset_c, idle_timeout_ms, Connection, self, on_idle);
    }

    /// Idle deadline reached with no activity for a full interval — tear down.
    /// (A `reset` before the deadline replaces this fire; a `cancel` delivers
    /// `error.Canceled`, which just drains the completion.)
    fn on_idle(
        self_opt: ?*Connection,
        _: *xev.Loop,
        _: *xev.Completion,
        result: xev.Timer.RunError!void,
    ) xev.CallbackAction {
        const self = self_opt.?;
        self.pending -= 1;
        self.timer_armed = false;
        if (self.closing) {
            self.maybe_release();
            return .disarm;
        }
        _ = result catch {
            self.maybe_release();
            return .disarm;
        };
        self.teardown();
        return .disarm;
    }

    fn on_timer_cancel(
        self_opt: ?*Connection,
        _: *xev.Loop,
        _: *xev.Completion,
        _: xev.Timer.CancelError!void,
    ) xev.CallbackAction {
        const self = self_opt.?;
        self.pending -= 1;
        self.maybe_release();
        return .disarm;
    }

    fn on_backend_connect(
        self_opt: ?*Connection,
        _: *xev.Loop,
        _: *xev.Completion,
        _: xev.TCP,
        result: xev.ConnectError!void,
    ) xev.CallbackAction {
        const self = self_opt.?;
        self.pending -= 1;
        if (self.closing) {
            self.maybe_release();
            return .disarm;
        }
        _ = result catch {
            self.teardown();
            return .disarm;
        };
        self.backend_ready = true;
        self.maybe_send_head();
        return .disarm;
    }

    fn on_head_read(
        self_opt: ?*Connection,
        loop: *xev.Loop,
        _: *xev.Completion,
        _: xev.TCP,
        _: xev.ReadBuffer,
        result: xev.ReadError!usize,
    ) xev.CallbackAction {
        const self = self_opt.?;
        self.pending -= 1;
        if (self.closing) {
            self.maybe_release();
            return .disarm;
        }
        const n = result catch {
            self.teardown();
            return .disarm;
        };
        self.bump_timer(loop);
        const fed = self.head_buf[self.head_len .. self.head_len + n];
        const consumed = self.head_parser.feed(fed);
        self.head_len += n;
        if (self.head_parser.state != .finished) {
            if (self.head_len == self.head_buf.len) {
                log.warn("request head exceeds {d} bytes", .{self.head_buf.len});
                self.teardown();
                return .disarm;
            }
            self.pending += 1;
            self.client.read(loop, &self.head_read_c, .{ .slice = self.head_buf[self.head_len..] }, Connection, self, on_head_read);
            return .disarm;
        }
        // Head complete. `head_end` is where the head stops; the rest is body.
        const head_end = self.head_len - (n - consumed);
        self.build_backend_head(head_end) catch {
            self.teardown();
            return .disarm;
        };
        self.head_ready = true;
        self.maybe_send_head();
        return .disarm;
    }

    /// Re-sign the request and assemble the rewritten head (+ any body bytes that
    /// arrived with the head) into `head_out`.
    fn build_backend_head(self: *Connection, head_end: usize) !void {
        const ctx = self.context;
        const head = self.head_buf[0..head_end];
        const parsed = try std.http.Server.Request.Head.parse(head);

        var amz_date: [16]u8 = undefined;
        httpx.format_amz_date(&amz_date, httpx.unix_seconds());
        const now_ns: i128 = @as(i128, @intCast(httpx.unix_seconds())) * std.time.ns_per_s;
        const creds = try ctx.provider.fetch(now_ns);

        const path, const query = httpx.split_target(parsed.target);
        var authorization_buf: [authorization_buffer_bytes]u8 = undefined;
        const authorization = try sigv4.sign(&authorization_buf, creds, ctx.region, .{
            .method = @tagName(parsed.method),
            .path = path,
            .query = query,
            .host = ctx.backend_authority,
            .amz_date = &amz_date,
        });

        var w = std.Io.Writer.fixed(&self.head_out);
        try w.print("{s} {s} HTTP/1.1\r\n", .{ @tagName(parsed.method), parsed.target });
        try w.print("host: {s}\r\n", .{ctx.backend_authority});
        try w.print("x-amz-content-sha256: {s}\r\n", .{sigv4.payload_hash_unsigned});
        try w.print("x-amz-date: {s}\r\n", .{&amz_date});
        if (creds.session_token) |token| try w.print("x-amz-security-token: {s}\r\n", .{token});
        try w.print("authorization: {s}\r\n", .{authorization});
        try w.writeAll("connection: close\r\n");

        var it = std.http.HeaderIterator.init(head);
        while (it.next()) |header| {
            if (is_managed(&managed_request_headers, header.name)) continue;
            try w.print("{s}: {s}\r\n", .{ header.name, header.value });
        }
        try w.writeAll("\r\n");
        // Body bytes that arrived with the head, forwarded ahead of the pump.
        try w.writeAll(self.head_buf[head_end..self.head_len]);
        self.head_out_len = w.end;
    }

    /// Once both the head is parsed and the backend is connected, send the
    /// rewritten head (+ leading body) to the backend, then start the pump.
    fn maybe_send_head(self: *Connection) void {
        if (!self.head_ready or !self.backend_ready) return;
        const loop = self.context.loop;
        self.pending += 1;
        self.backend.queueWrite(loop, &self.head_write_queue, &self.head_write_req, .{ .slice = self.head_out[0..self.head_out_len] }, Connection, self, on_head_sent);
    }

    fn on_head_sent(
        self_opt: ?*Connection,
        loop: *xev.Loop,
        _: *xev.Completion,
        _: xev.TCP,
        _: xev.WriteBuffer,
        result: xev.WriteError!usize,
    ) xev.CallbackAction {
        const self = self_opt.?;
        self.pending -= 1;
        if (self.closing) {
            self.maybe_release();
            return .disarm;
        }
        _ = result catch {
            self.teardown();
            return .disarm;
        };
        self.arm_client_read(loop);
        self.arm_backend_read(loop);
        return .disarm;
    }

    fn arm_client_read(self: *Connection, loop: *xev.Loop) void {
        self.pending += 1;
        self.client.read(loop, &self.client_read_c, .{ .slice = &self.c2b_buf }, Connection, self, on_client_read);
    }

    fn arm_backend_read(self: *Connection, loop: *xev.Loop) void {
        self.pending += 1;
        self.backend.read(loop, &self.backend_read_c, .{ .slice = &self.b2c_buf }, Connection, self, on_backend_read);
    }

    fn on_client_read(
        self_opt: ?*Connection,
        loop: *xev.Loop,
        _: *xev.Completion,
        _: xev.TCP,
        buffer: xev.ReadBuffer,
        result: xev.ReadError!usize,
    ) xev.CallbackAction {
        const self = self_opt.?;
        self.pending -= 1;
        if (self.closing) {
            self.maybe_release();
            return .disarm;
        }
        const n = result catch |err| {
            self.on_read_end(loop, .client, err);
            return .disarm;
        };
        self.bump_timer(loop);
        self.pending += 1;
        self.backend.queueWrite(loop, &self.c2b_queue, &self.c2b_req, .{ .slice = buffer.slice[0..n] }, Connection, self, on_backend_written);
        return .disarm;
    }

    fn on_backend_written(
        self_opt: ?*Connection,
        loop: *xev.Loop,
        _: *xev.Completion,
        _: xev.TCP,
        _: xev.WriteBuffer,
        result: xev.WriteError!usize,
    ) xev.CallbackAction {
        const self = self_opt.?;
        self.pending -= 1;
        if (self.closing) {
            self.maybe_release();
            return .disarm;
        }
        _ = result catch {
            self.teardown();
            return .disarm;
        };
        if (self.client_eof) return .disarm;
        self.arm_client_read(loop);
        return .disarm;
    }

    fn on_backend_read(
        self_opt: ?*Connection,
        loop: *xev.Loop,
        _: *xev.Completion,
        _: xev.TCP,
        buffer: xev.ReadBuffer,
        result: xev.ReadError!usize,
    ) xev.CallbackAction {
        const self = self_opt.?;
        self.pending -= 1;
        if (self.closing) {
            self.maybe_release();
            return .disarm;
        }
        const n = result catch |err| {
            self.on_read_end(loop, .backend, err);
            return .disarm;
        };
        self.bump_timer(loop);
        self.pending += 1;
        self.client.queueWrite(loop, &self.b2c_queue, &self.b2c_req, .{ .slice = buffer.slice[0..n] }, Connection, self, on_client_written);
        return .disarm;
    }

    fn on_client_written(
        self_opt: ?*Connection,
        loop: *xev.Loop,
        _: *xev.Completion,
        _: xev.TCP,
        _: xev.WriteBuffer,
        result: xev.WriteError!usize,
    ) xev.CallbackAction {
        const self = self_opt.?;
        self.pending -= 1;
        if (self.closing) {
            self.maybe_release();
            return .disarm;
        }
        _ = result catch {
            self.teardown();
            return .disarm;
        };
        if (self.backend_eof) return .disarm;
        self.arm_backend_read(loop);
        return .disarm;
    }

    const Side = enum { client, backend };

    fn on_read_end(self: *Connection, loop: *xev.Loop, side: Side, err: xev.ReadError) void {
        if (err != error.EOF) {
            self.teardown();
            return;
        }
        switch (side) {
            .client => self.client_eof = true,
            .backend => self.backend_eof = true,
        }
        if (self.client_eof and self.backend_eof) {
            self.teardown();
            return;
        }
        const peer = switch (side) {
            .client => self.backend,
            .backend => self.client,
        };
        self.pending += 1;
        peer.shutdown(loop, &self.shutdown_c, Connection, self, on_shutdown);
    }

    fn on_shutdown(
        self_opt: ?*Connection,
        _: *xev.Loop,
        _: *xev.Completion,
        _: xev.TCP,
        _: xev.ShutdownError!void,
    ) xev.CallbackAction {
        const self = self_opt.?;
        self.pending -= 1;
        if (self.closing) self.maybe_release();
        return .disarm;
    }

    fn teardown(self: *Connection) void {
        if (self.closing) return;
        self.closing = true;
        const loop = self.context.loop;
        // Cancel the idle timer so its slot doesn't linger past teardown.
        if (self.timer_armed) {
            self.timer_armed = false;
            self.pending += 1;
            self.idle_timer.cancel(loop, &self.idle_timer_c, &self.idle_cancel_c, Connection, self, on_timer_cancel);
        }
        self.pending += 1;
        self.client.close(loop, &self.client_close_c, Connection, self, on_close);
        if (self.backend_valid) {
            self.pending += 1;
            self.backend.close(loop, &self.backend_close_c, Connection, self, on_close);
        }
    }

    fn on_close(
        self_opt: ?*Connection,
        _: *xev.Loop,
        _: *xev.Completion,
        _: xev.TCP,
        _: xev.CloseError!void,
    ) xev.CallbackAction {
        const self = self_opt.?;
        self.pending -= 1;
        self.maybe_release();
        return .disarm;
    }

    fn maybe_release(self: *Connection) void {
        if (self.closing and self.pending == 0) {
            self.context.release(self.context.release_ctx, self);
        }
    }
};

fn is_managed(list: []const []const u8, name: []const u8) bool {
    for (list) |managed| {
        if (std.ascii.eqlIgnoreCase(name, managed)) return true;
    }
    return false;
}
