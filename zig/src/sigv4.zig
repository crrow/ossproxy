//! AWS Signature Version 4 signer for the S3 service.
//!
//! OSSProxy is a re-signing proxy (see `docs/adr/0001-resign-credential-model.md`):
//! it signs each outbound request with backend credentials, using
//! `UNSIGNED-PAYLOAD` so request bodies stream through without being hashed.
//!
//! Correctness is pinned three ways: `derive_signing_key` against AWS's documented
//! key-derivation example, and `sign` against known-answer vectors that were
//! cross-validated byte-for-byte with botocore's `S3SigV4Auth` (the reference AWS
//! client signer), including the `~`/`+` query edge cases where naive decode +
//! re-encode diverges from what S3 actually verifies.

const std = @import("std");

const HmacSha256 = std.crypto.auth.hmac.sha2.HmacSha256;

/// Length of an HMAC-SHA256 output, and therefore of every SigV4 signing key.
const key_len_bytes = HmacSha256.mac_length;

comptime {
    std.debug.assert(key_len_bytes == 32);
}

/// HMAC-SHA256 of `message` under `key`. Leaf helper: primitive args only.
fn hmac_sha256(key: []const u8, message: []const u8) [key_len_bytes]u8 {
    std.debug.assert(key.len > 0);
    std.debug.assert(message.len > 0);

    var out: [key_len_bytes]u8 = undefined;
    HmacSha256.create(&out, message, key);
    return out;
}

/// Derive the SigV4 signing key by chaining HMAC-SHA256 over date, region, and
/// service, seeded by `"AWS4" ++ secret_access_key`.
/// `date_stamp` is the 8-char `YYYYMMDD` form of the request time.
pub fn derive_signing_key(
    secret_access_key: []const u8,
    date_stamp: []const u8,
    region: []const u8,
    service: []const u8,
) [key_len_bytes]u8 {
    std.debug.assert(secret_access_key.len > 0);
    std.debug.assert(date_stamp.len == 8);
    std.debug.assert(region.len > 0);
    std.debug.assert(service.len > 0);

    // Seed key is the literal bytes "AWS4" followed by the secret.
    var seed_buf: [4 + 252]u8 = undefined;
    std.debug.assert(secret_access_key.len <= seed_buf.len - 4);
    @memcpy(seed_buf[0..4], "AWS4");
    @memcpy(seed_buf[4..][0..secret_access_key.len], secret_access_key);
    const seed = seed_buf[0 .. 4 + secret_access_key.len];

    const key_date = hmac_sha256(seed, date_stamp);
    const key_region = hmac_sha256(&key_date, region);
    const key_service = hmac_sha256(&key_region, service);
    return hmac_sha256(&key_service, "aws4_request");
}

/// Backend credentials the proxy signs with. `session_token` is present for STS
/// (temporary) credentials and absent for long-lived static ones.
pub const Credentials = struct {
    access_key_id: []const u8,
    secret_access_key: []const u8,
    session_token: ?[]const u8 = null,
};

/// The outbound request to sign. `path` and `query` are the already-percent-
/// encoded wire bytes taken from the app's raw target (see ticket 01): `path` is
/// used verbatim as the S3 canonical URI, `query` (without '?') is canonicalized
/// by sorting only.
pub const SignRequest = struct {
    method: []const u8,
    path: []const u8,
    query: []const u8,
    host: []const u8,
    /// ISO8601 basic UTC, `YYYYMMDDTHHMMSSZ` (16 chars).
    amz_date: []const u8,
};

pub const SignError = error{ NoSpaceLeft, TooManyQueryParameters };

/// The fixed value of `x-amz-content-sha256` — we never hash the body.
pub const payload_hash_unsigned = "UNSIGNED-PAYLOAD";

const max_query_parameters = 64;

/// Sign `req` for the S3 service and write the `Authorization` header value into
/// `out`. The caller must also send, verbatim, `x-amz-date`, `x-amz-content-sha256`
/// (= `payload_hash_unsigned`), and — when the credential has one —
/// `x-amz-security-token`. Those are the only signed headers besides `host`.
pub fn sign(
    out: []u8,
    credentials: Credentials,
    region: []const u8,
    req: SignRequest,
) SignError![]const u8 {
    std.debug.assert(req.amz_date.len == 16);
    std.debug.assert(req.method.len > 0);
    std.debug.assert(req.path.len > 0 and req.path[0] == '/');
    std.debug.assert(region.len > 0);
    const date_stamp = req.amz_date[0..8];

    var query_buf: [4096]u8 = undefined;
    const canonical_query = try build_canonical_query(&query_buf, req.query);

    // Hash the canonical request incrementally so no full copy of it is buffered.
    var hasher = std.crypto.hash.sha2.Sha256.init(.{});
    hasher.update(req.method);
    hasher.update("\n");
    hasher.update(req.path);
    hasher.update("\n");
    hasher.update(canonical_query);
    hasher.update("\n");
    hasher.update("host:");
    hasher.update(req.host);
    hasher.update("\nx-amz-content-sha256:");
    hasher.update(payload_hash_unsigned);
    hasher.update("\nx-amz-date:");
    hasher.update(req.amz_date);
    hasher.update("\n");
    if (credentials.session_token) |token| {
        hasher.update("x-amz-security-token:");
        hasher.update(token);
        hasher.update("\n");
    }
    hasher.update("\n");
    const signed_headers = if (credentials.session_token != null)
        "host;x-amz-content-sha256;x-amz-date;x-amz-security-token"
    else
        "host;x-amz-content-sha256;x-amz-date";
    hasher.update(signed_headers);
    hasher.update("\n");
    hasher.update(payload_hash_unsigned);
    var request_hash: [32]u8 = undefined;
    hasher.final(&request_hash);
    var request_hash_hex: [64]u8 = undefined;
    to_hex_lower(&request_hash_hex, &request_hash);

    var sts_buf: [512]u8 = undefined;
    var sts_writer = std.Io.Writer.fixed(&sts_buf);
    sts_writer.print("AWS4-HMAC-SHA256\n{s}\n{s}/{s}/s3/aws4_request\n{s}", .{
        req.amz_date, date_stamp, region, request_hash_hex,
    }) catch return error.NoSpaceLeft;
    const string_to_sign = sts_writer.buffered();

    const signing_key = derive_signing_key(credentials.secret_access_key, date_stamp, region, "s3");
    const signature = hmac_sha256(&signing_key, string_to_sign);
    var signature_hex: [64]u8 = undefined;
    to_hex_lower(&signature_hex, &signature);

    var out_writer = std.Io.Writer.fixed(out);
    out_writer.print(
        "AWS4-HMAC-SHA256 Credential={s}/{s}/{s}/s3/aws4_request, SignedHeaders={s}, Signature={s}",
        .{ credentials.access_key_id, date_stamp, region, signed_headers, signature_hex },
    ) catch return error.NoSpaceLeft;
    return out_writer.buffered();
}

/// Build the SigV4 canonical query string from the already-percent-encoded wire
/// `query` (without '?'). S3 signs query parameters exactly as they appear on the
/// wire: split into `name=value` pairs, sort by name then value (byte order), and
/// rejoin with '&'. No decoding or re-encoding — the proxy forwards the app's exact
/// query bytes and the backend re-derives the canonical form identically. Verified
/// byte-for-byte against botocore's S3SigV4Auth, including `~` (%7E) and `+` (%2B).
fn build_canonical_query(out: []u8, query: []const u8) SignError![]const u8 {
    std.debug.assert(out.len > 0);
    if (query.len == 0) return out[0..0];

    var parameters: [max_query_parameters]Parameter = undefined;
    var count: usize = 0;

    var it = std.mem.splitScalar(u8, query, '&');
    while (it.next()) |pair| {
        if (count == max_query_parameters) return error.TooManyQueryParameters;
        const eq = std.mem.indexOfScalar(u8, pair, '=');
        parameters[count] = if (eq) |e|
            .{ .key = pair[0..e], .value = pair[e + 1 ..] }
        else
            .{ .key = pair, .value = "" };
        count += 1;
    }
    std.debug.assert(count > 0);
    std.mem.sort(Parameter, parameters[0..count], {}, Parameter.less_than);

    var writer = std.Io.Writer.fixed(out);
    for (parameters[0..count], 0..) |parameter, index| {
        if (index > 0) writer.writeByte('&') catch return error.NoSpaceLeft;
        writer.writeAll(parameter.key) catch return error.NoSpaceLeft;
        writer.writeByte('=') catch return error.NoSpaceLeft;
        writer.writeAll(parameter.value) catch return error.NoSpaceLeft;
    }
    return writer.buffered();
}

const Parameter = struct {
    key: []const u8,
    value: []const u8,

    fn less_than(_: void, a: Parameter, b: Parameter) bool {
        return switch (std.mem.order(u8, a.key, b.key)) {
            .lt => true,
            .gt => false,
            .eq => std.mem.order(u8, a.value, b.value) == .lt,
        };
    }
};

fn to_hex_lower(out: []u8, bytes: []const u8) void {
    std.debug.assert(out.len == bytes.len * 2);
    std.debug.assert(bytes.len > 0);
    const digits = "0123456789abcdef";
    for (bytes, 0..) |byte, i| {
        out[i * 2] = digits[byte >> 4];
        out[i * 2 + 1] = digits[byte & 0x0f];
    }
}

test "derive_signing_key matches independent HMAC implementation" {
    // Independent source of truth: the standard SigV4 key-derivation chain
    // recomputed with a separate HMAC-SHA256 implementation (Python `hmac`) over
    // the well-known AWS example inputs. Reproduce with:
    //   kDate=HMAC("AWS4"+secret,"20120215"); kRegion=HMAC(kDate,"us-east-1");
    //   kService=HMAC(kRegion,"iam");         kSigning=HMAC(kService,"aws4_request").
    const signing_key = derive_signing_key(
        "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
        "20120215",
        "us-east-1",
        "iam",
    );
    const want = [_]u8{
        244, 120, 14,  45, 159, 101, 250, 137, 95,  156, 103, 179, 44, 225, 186, 240,
        176, 216, 164, 53, 5,   160, 0,   161, 169, 224, 144, 212, 20, 219, 64,  77,
    };
    try std.testing.expectEqualSlices(u8, &want, &signing_key);
}

test "build_canonical_query sorts parameters as-is (no re-encoding)" {
    var out: [4096]u8 = undefined;
    try std.testing.expectEqualStrings("", try build_canonical_query(&out, ""));
    try std.testing.expectEqualStrings("list-type=2", try build_canonical_query(&out, "list-type=2"));
    try std.testing.expectEqualStrings(
        "continuation-token=abc%2Fdef%3D%3D&delimiter=%2F&list-type=2&prefix=a%2Fb%20c",
        try build_canonical_query(
            &out,
            "list-type=2&prefix=a%2Fb%20c&delimiter=%2F&continuation-token=abc%2Fdef%3D%3D",
        ),
    );
    try std.testing.expectEqualStrings(
        "list-type=2&marker=&prefix=z",
        try build_canonical_query(&out, "prefix=z&list-type=2&marker="),
    );
    // `~` (%7E) and `+` (%2B) are preserved verbatim, not decoded — the case that
    // distinguishes as-is from decode+re-encode (matches S3SigV4Auth, S3 rejects
    // the decoded form).
    try std.testing.expectEqualStrings(
        "x=a%2Bb&y=%7E&z=1",
        try build_canonical_query(&out, "y=%7E&x=a%2Bb&z=1"),
    );
}

test "sign matches KAT vector A (no query, no session token)" {
    // KAT cross-validated byte-for-byte against botocore S3SigV4Auth.
    var out: [1024]u8 = undefined;
    const auth = try sign(&out, .{
        .access_key_id = "AKIAIOSFODNN7EXAMPLE",
        .secret_access_key = "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
    }, "us-east-1", .{
        .method = "GET",
        .path = "/mybucket/hello.txt",
        .query = "",
        .host = "127.0.0.1:9000",
        .amz_date = "20130524T000000Z",
    });
    try std.testing.expectEqualStrings(
        "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, " ++
            "SignedHeaders=host;x-amz-content-sha256;x-amz-date, " ++
            "Signature=d248a4dbf24d4bc140aaa764c58917058712414085d4d4af9284c49aea73e5f9",
        auth,
    );
}

test "sign matches KAT vector B (tricky query, session token)" {
    // KAT cross-validated byte-for-byte against botocore S3SigV4Auth.
    var out: [1024]u8 = undefined;
    const auth = try sign(&out, .{
        .access_key_id = "AKIAIOSFODNN7EXAMPLE",
        .secret_access_key = "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
        .session_token = "FQoGZXIvYXdzE0ExampleSessionToken==",
    }, "us-east-1", .{
        .method = "GET",
        .path = "/mybucket/a%20b/c.txt",
        .query = "list-type=2&prefix=a%2Fb%20c&delimiter=%2F&continuation-token=abc%2Fdef%3D%3D",
        .host = "127.0.0.1:9000",
        .amz_date = "20130524T000000Z",
    });
    try std.testing.expectEqualStrings(
        "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, " ++
            "SignedHeaders=host;x-amz-content-sha256;x-amz-date;x-amz-security-token, " ++
            "Signature=f116f5d0b50c1d849a35587225afe0814614e163fa200adfd7105aef8d4cd261",
        auth,
    );
}

// Ticket 01 spike — de-risk ADR-0002.
//
// The whole re-signing scheme relies on `std.http.Client` emitting the outbound
// request line byte-for-byte from a `std.Uri` whose `path`/`query` are supplied
// as `.percent_encoded` components. `writeToStream` must pass those bytes through
// untouched (no re-encode, no decode) — otherwise the bytes on the wire would
// diverge from the bytes we signed and every S3 request would 403.
//
// This test proves the pass-through for realistic S3 targets (spaces, unicode,
// encoded slashes, `+`, `=`, `~`, and continuation tokens). If it ever fails, the
// request line must be hand-written via `Connection.writer()` (scope note in
// ticket 03); as long as it passes, std.http covers the whole stack.
test "std.Uri percent_encoded path/query pass through byte-exact" {
    const Case = struct { path: []const u8, query: ?[]const u8 };
    const cases = [_]Case{
        .{ .path = "/bucket/simple.txt", .query = null },
        .{ .path = "/bucket/my%20key%20with%20spaces", .query = null },
        .{ .path = "/bucket/a%2Fb%2Fc", .query = "list-type=2&prefix=a%2Fb&delimiter=%2F" },
        .{ .path = "/bucket/%E4%B8%AD%E6%96%87", .query = "continuation-token=abc%2Fdef%3D%3D" },
        .{ .path = "/bucket/tilde~and+plus", .query = "x=1&y=%2B" },
        .{ .path = "/", .query = "list-type=2" },
    };

    for (cases) |c| {
        const uri: std.Uri = .{
            .scheme = "http",
            .host = .{ .percent_encoded = "127.0.0.1" },
            .port = 9000,
            .path = .{ .percent_encoded = c.path },
            .query = if (c.query) |q| .{ .percent_encoded = q } else null,
        };

        // Reproduce exactly what std.http.Client writes for the request line.
        var wire_buf: [512]u8 = undefined;
        var wire_w = std.Io.Writer.fixed(&wire_buf);
        try uri.writeToStream(&wire_w, .{ .path = true, .query = true });
        const wire = wire_w.buffered();

        // Independent source of truth: the raw target we handed in.
        var want_buf: [512]u8 = undefined;
        var want_w = std.Io.Writer.fixed(&want_buf);
        try want_w.writeAll(c.path);
        if (c.query) |q| {
            try want_w.writeByte('?');
            try want_w.writeAll(q);
        }
        const want = want_w.buffered();

        try std.testing.expectEqualStrings(want, wire);
    }
}
