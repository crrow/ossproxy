//! Pure HTTP/SigV4 helper functions for the proxy data plane (no I/O).

const std = @import("std");
const posix = std.posix;

// Zig 0.16 dropped std.posix's clock wrapper; call libc directly. CLOCK_REALTIME
// is 0 on both Linux and Darwin.
extern "c" fn clock_gettime(clk_id: c_int, tp: *posix.timespec) c_int;
const clock_realtime: c_int = 0;

/// Current wall-clock time as whole seconds since the Unix epoch.
pub fn unix_seconds() u64 {
    var ts: posix.timespec = undefined;
    std.debug.assert(clock_gettime(clock_realtime, &ts) == 0);
    std.debug.assert(ts.sec > 0);
    return @intCast(ts.sec);
}

/// Format `timestamp_s` (Unix seconds, UTC) as the SigV4 basic ISO8601 stamp
/// `YYYYMMDDTHHMMSSZ` into `out`.
pub fn format_amz_date(out: *[16]u8, timestamp_s: u64) void {
    const epoch_seconds = std.time.epoch.EpochSeconds{ .secs = timestamp_s };
    const epoch_day = epoch_seconds.getEpochDay();
    const year_day = epoch_day.calculateYearDay();
    const month_day = year_day.calculateMonthDay();
    const day_seconds = epoch_seconds.getDaySeconds();

    std.debug.assert(year_day.year < 10000);
    const written = std.fmt.bufPrint(out, "{d:0>4}{d:0>2}{d:0>2}T{d:0>2}{d:0>2}{d:0>2}Z", .{
        year_day.year,
        @intFromEnum(month_day.month),
        @as(u16, month_day.day_index) + 1,
        day_seconds.getHoursIntoDay(),
        day_seconds.getMinutesIntoHour(),
        day_seconds.getSecondsIntoMinute(),
    }) catch unreachable;
    std.debug.assert(written.len == 16);
}

/// Split an HTTP request target into (path, query) — query has no leading '?'.
pub fn split_target(target: []const u8) struct { []const u8, []const u8 } {
    if (std.mem.indexOfScalar(u8, target, '?')) |q| {
        return .{ target[0..q], target[q + 1 ..] };
    }
    return .{ target, "" };
}

test "format_amz_date formats the SigV4 timestamp" {
    var buf: [16]u8 = undefined;
    format_amz_date(&buf, 1369353600);
    try std.testing.expectEqualStrings("20130524T000000Z", &buf);
    format_amz_date(&buf, 1704164645);
    try std.testing.expectEqualStrings("20240102T030405Z", &buf);
}

test "split_target separates path and query" {
    {
        const path, const query = split_target("/bucket/key");
        try std.testing.expectEqualStrings("/bucket/key", path);
        try std.testing.expectEqualStrings("", query);
    }
    {
        const path, const query = split_target("/b?list-type=2&x=1");
        try std.testing.expectEqualStrings("/b", path);
        try std.testing.expectEqualStrings("list-type=2&x=1", query);
    }
}

test "unix_seconds is a sane recent timestamp" {
    try std.testing.expect(unix_seconds() > 1_700_000_000); // after 2023-11-14
}
