use std::time::SystemTime;

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use bytes::Bytes;
use ossproxy_core::{
    PostPolicyAuthentication, PostPolicySignatureVersion, SigningCredentials,
    s3_post_policy_authentication,
};
use serde_json::{Map, Value};
use thiserror::Error;

const MAX_MULTIPART_BOUNDARY_BYTES: usize = 70;
const MAX_FORM_FIELDS: usize = 128;

pub(crate) enum BodyAction {
    Buffered,
    Replace(Bytes),
}

pub(crate) struct BrowserPostRewriter {
    boundary: Box<[u8]>,
    next_boundary: Box<[u8]>,
    buffered: Vec<u8>,
    maximum_metadata_bytes: usize,
}

impl BrowserPostRewriter {
    pub(crate) fn from_content_type(
        content_type: &str,
        maximum_metadata_bytes: usize,
    ) -> Result<Self, BrowserPostError> {
        let boundary = parse_boundary(content_type)?;
        let mut delimiter = Vec::with_capacity(boundary.len() + 2);
        delimiter.extend_from_slice(b"--");
        delimiter.extend_from_slice(boundary.as_bytes());
        let mut next_boundary = Vec::with_capacity(delimiter.len() + 2);
        next_boundary.extend_from_slice(b"\r\n");
        next_boundary.extend_from_slice(&delimiter);
        Ok(Self {
            boundary: delimiter.into_boxed_slice(),
            next_boundary: next_boundary.into_boxed_slice(),
            buffered: Vec::new(),
            maximum_metadata_bytes,
        })
    }

    pub(crate) fn process_chunk(
        &mut self,
        chunk: &Bytes,
        end_of_stream: bool,
        region: &str,
        credentials: &SigningCredentials,
        now: SystemTime,
    ) -> Result<BodyAction, BrowserPostError> {
        let remaining = self
            .maximum_metadata_bytes
            .saturating_sub(self.buffered.len());
        let scan_bytes = remaining.min(chunk.len());
        self.buffered.extend_from_slice(&chunk[..scan_bytes]);

        match locate_file_part(&self.buffered, &self.boundary, &self.next_boundary)? {
            LocateResult::NeedMore => {
                if scan_bytes != chunk.len() {
                    return Err(BrowserPostError::MetadataTooLarge);
                }
                if end_of_stream {
                    return Err(BrowserPostError::MissingFilePart);
                }
                Ok(BodyAction::Buffered)
            }
            LocateResult::Found(parsed) => {
                let prefix = rewrite_prefix(
                    &self.buffered,
                    &self.boundary,
                    &parsed,
                    region,
                    credentials,
                    now,
                )?;
                if prefix.len() > self.maximum_metadata_bytes {
                    return Err(BrowserPostError::RewrittenMetadataTooLarge);
                }

                let buffered_file = &self.buffered[parsed.file_content_start..];
                let unscanned_file = &chunk[scan_bytes..];
                let mut output =
                    Vec::with_capacity(prefix.len() + buffered_file.len() + unscanned_file.len());
                output.extend_from_slice(&prefix);
                output.extend_from_slice(buffered_file);
                output.extend_from_slice(unscanned_file);
                self.buffered = Vec::new();
                Ok(BodyAction::Replace(Bytes::from(output)))
            }
        }
    }
}

#[derive(Debug, Error)]
pub(crate) enum BrowserPostError {
    #[error("multipart/form-data requires one valid boundary parameter")]
    InvalidBoundary,
    #[error("multipart form metadata exceeds its configured byte limit")]
    MetadataTooLarge,
    #[error("multipart form contains more than 128 metadata fields")]
    TooManyFields,
    #[error("multipart form is malformed")]
    MalformedMultipart,
    #[error("multipart form has no final file field")]
    MissingFilePart,
    #[error("S3 POST policy is not valid base64 JSON")]
    InvalidPolicy,
    #[error("rewritten multipart metadata exceeds its configured byte limit")]
    RewrittenMetadataTooLarge,
    #[error("S3 POST policy could not be signed")]
    Signing,
}

struct ParsedPrefix<'a> {
    fields: Vec<FormField<'a>>,
    file_boundary_start: usize,
    file_content_start: usize,
}

struct FormField<'a> {
    name: &'a str,
    value: &'a [u8],
}

enum LocateResult<'a> {
    NeedMore,
    Found(ParsedPrefix<'a>),
}

fn locate_file_part<'a>(
    body: &'a [u8],
    boundary: &[u8],
    next_boundary: &[u8],
) -> Result<LocateResult<'a>, BrowserPostError> {
    let mut fields = Vec::new();
    let mut cursor = 0;
    loop {
        if body.len() < cursor + boundary.len() + 2 {
            return Ok(LocateResult::NeedMore);
        }
        if !body[cursor..].starts_with(boundary) {
            return Err(BrowserPostError::MalformedMultipart);
        }
        let boundary_end = cursor + boundary.len();
        if &body[boundary_end..boundary_end + 2] == b"--" {
            return Err(BrowserPostError::MissingFilePart);
        }
        if &body[boundary_end..boundary_end + 2] != b"\r\n" {
            return Err(BrowserPostError::MalformedMultipart);
        }

        let headers_start = boundary_end + 2;
        let Some(relative_headers_end) = find_bytes(&body[headers_start..], b"\r\n\r\n") else {
            return Ok(LocateResult::NeedMore);
        };
        let headers_end = headers_start + relative_headers_end;
        let value_start = headers_end + 4;
        let name = form_field_name(&body[headers_start..headers_end])?;
        if name.eq_ignore_ascii_case("file") {
            return Ok(LocateResult::Found(ParsedPrefix {
                fields,
                file_boundary_start: cursor,
                file_content_start: value_start,
            }));
        }
        if fields.len() == MAX_FORM_FIELDS {
            return Err(BrowserPostError::TooManyFields);
        }

        let Some(relative_boundary_start) =
            find_valid_boundary(&body[value_start..], next_boundary)
        else {
            return Ok(LocateResult::NeedMore);
        };
        let boundary_start = value_start + relative_boundary_start;
        fields.push(FormField {
            name,
            value: &body[value_start..boundary_start],
        });
        cursor = boundary_start + 2;
    }
}

fn form_field_name(headers: &[u8]) -> Result<&str, BrowserPostError> {
    let headers = std::str::from_utf8(headers).map_err(|_| BrowserPostError::MalformedMultipart)?;
    let disposition = headers
        .split("\r\n")
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("content-disposition")
                .then_some(value.trim())
        })
        .ok_or(BrowserPostError::MalformedMultipart)?;
    let mut parameters = disposition.split(';').map(str::trim);
    if !parameters
        .next()
        .is_some_and(|value| value.eq_ignore_ascii_case("form-data"))
    {
        return Err(BrowserPostError::MalformedMultipart);
    }
    let name = parameters
        .find_map(|parameter| {
            let (key, value) = parameter.split_once('=')?;
            key.trim()
                .eq_ignore_ascii_case("name")
                .then(|| value.trim())
        })
        .and_then(|value| value.strip_prefix('"')?.strip_suffix('"'))
        .ok_or(BrowserPostError::MalformedMultipart)?;
    if name.is_empty()
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'"' | b'\\'))
    {
        return Err(BrowserPostError::MalformedMultipart);
    }
    Ok(name)
}

fn find_valid_boundary(haystack: &[u8], boundary: &[u8]) -> Option<usize> {
    let mut searched = 0;
    while let Some(relative) = find_bytes(&haystack[searched..], boundary) {
        let candidate = searched + relative;
        let suffix = &haystack[candidate + boundary.len()..];
        if suffix.starts_with(b"\r\n") || suffix.starts_with(b"--") {
            return Some(candidate);
        }
        searched = candidate + 1;
    }
    None
}

fn rewrite_prefix(
    buffered: &[u8],
    boundary: &[u8],
    parsed: &ParsedPrefix<'_>,
    region: &str,
    credentials: &SigningCredentials,
    now: SystemTime,
) -> Result<Vec<u8>, BrowserPostError> {
    let Some(policy_field) = parsed
        .fields
        .iter()
        .find(|field| field.name.eq_ignore_ascii_case("policy"))
    else {
        return Ok(buffered[..parsed.file_content_start].to_vec());
    };
    let version = signature_version(&parsed.fields);
    let (base64_policy, authentication) =
        rewrite_and_sign_policy(policy_field.value, version, region, credentials, now)?;

    let mut output = Vec::with_capacity(parsed.file_content_start + 512);
    for field in &parsed.fields {
        if !is_authentication_field(field.name) && !field.name.eq_ignore_ascii_case("policy") {
            append_field(&mut output, boundary, field.name, field.value);
        }
    }
    append_authentication_fields(
        &mut output,
        boundary,
        version,
        &base64_policy,
        &authentication,
    );
    output.extend_from_slice(&buffered[parsed.file_boundary_start..parsed.file_content_start]);
    Ok(output)
}

fn rewrite_and_sign_policy(
    encoded_policy: &[u8],
    version: PostPolicySignatureVersion,
    region: &str,
    credentials: &SigningCredentials,
    now: SystemTime,
) -> Result<(String, PostPolicyAuthentication), BrowserPostError> {
    let decoded = BASE64_STANDARD
        .decode(encoded_policy)
        .map_err(|_| BrowserPostError::InvalidPolicy)?;
    let mut policy: Value =
        serde_json::from_slice(&decoded).map_err(|_| BrowserPostError::InvalidPolicy)?;
    let signing_fields = s3_post_policy_authentication(b"", version, region, credentials, now)
        .map_err(|_| BrowserPostError::Signing)?;
    if let Some(conditions) = policy
        .as_object_mut()
        .and_then(|object| object.get_mut("conditions"))
        .and_then(Value::as_array_mut)
    {
        conditions.retain(|condition| !condition_references_authentication(condition));
        append_authentication_conditions(conditions, version, &signing_fields);
    }
    let policy = serde_json::to_vec(&policy).map_err(|_| BrowserPostError::InvalidPolicy)?;
    let base64_policy = BASE64_STANDARD.encode(policy);
    let authentication =
        s3_post_policy_authentication(base64_policy.as_bytes(), version, region, credentials, now)
            .map_err(|_| BrowserPostError::Signing)?;
    Ok((base64_policy, authentication))
}

fn signature_version(fields: &[FormField<'_>]) -> PostPolicySignatureVersion {
    if fields.iter().any(|field| {
        matches_ascii_case(
            field.name,
            &["x-amz-algorithm", "x-amz-credential", "x-amz-date"],
        )
    }) {
        PostPolicySignatureVersion::V4
    } else if fields
        .iter()
        .any(|field| field.name.eq_ignore_ascii_case("AWSAccessKeyId"))
    {
        PostPolicySignatureVersion::V2
    } else {
        PostPolicySignatureVersion::V4
    }
}

fn append_authentication_conditions(
    conditions: &mut Vec<Value>,
    version: PostPolicySignatureVersion,
    authentication: &PostPolicyAuthentication,
) {
    if version == PostPolicySignatureVersion::V4 {
        append_exact_condition(
            conditions,
            "x-amz-algorithm",
            authentication
                .algorithm
                .as_deref()
                .expect("SigV4 always has an algorithm"),
        );
        append_exact_condition(
            conditions,
            "x-amz-credential",
            authentication
                .credential
                .as_deref()
                .expect("SigV4 always has a credential scope"),
        );
        append_exact_condition(
            conditions,
            "x-amz-date",
            authentication
                .date
                .as_deref()
                .expect("SigV4 always has a date"),
        );
    }
    if let Some(token) = authentication.session_token.as_deref() {
        append_exact_condition(conditions, "x-amz-security-token", token);
    }
}

fn append_exact_condition(conditions: &mut Vec<Value>, name: &str, value: &str) {
    let mut condition = Map::new();
    condition.insert(name.to_owned(), Value::String(value.to_owned()));
    conditions.push(Value::Object(condition));
}

fn condition_references_authentication(condition: &Value) -> bool {
    if let Some(object) = condition.as_object() {
        return object.keys().any(|name| is_authentication_field(name));
    }
    condition
        .as_array()
        .and_then(|items| items.get(1))
        .and_then(Value::as_str)
        .is_some_and(|name| is_authentication_field(name.trim_start_matches('$')))
}

fn append_authentication_fields(
    output: &mut Vec<u8>,
    boundary: &[u8],
    version: PostPolicySignatureVersion,
    policy: &str,
    authentication: &PostPolicyAuthentication,
) {
    match version {
        PostPolicySignatureVersion::V2 => {
            append_field(
                output,
                boundary,
                "AWSAccessKeyId",
                authentication.access_key_id.as_bytes(),
            );
        }
        PostPolicySignatureVersion::V4 => {
            append_field(
                output,
                boundary,
                "x-amz-algorithm",
                authentication
                    .algorithm
                    .as_deref()
                    .expect("SigV4 always has an algorithm")
                    .as_bytes(),
            );
            append_field(
                output,
                boundary,
                "x-amz-credential",
                authentication
                    .credential
                    .as_deref()
                    .expect("SigV4 always has a credential scope")
                    .as_bytes(),
            );
            append_field(
                output,
                boundary,
                "x-amz-date",
                authentication
                    .date
                    .as_deref()
                    .expect("SigV4 always has a date")
                    .as_bytes(),
            );
        }
    }
    if let Some(token) = authentication.session_token.as_deref() {
        append_field(output, boundary, "x-amz-security-token", token.as_bytes());
    }
    append_field(output, boundary, "policy", policy.as_bytes());
    append_field(
        output,
        boundary,
        if version == PostPolicySignatureVersion::V4 {
            "x-amz-signature"
        } else {
            "signature"
        },
        authentication.signature.as_bytes(),
    );
}

fn append_field(output: &mut Vec<u8>, boundary: &[u8], name: &str, value: &[u8]) {
    output.extend_from_slice(boundary);
    output.extend_from_slice(b"\r\nContent-Disposition: form-data; name=\"");
    output.extend_from_slice(name.as_bytes());
    output.extend_from_slice(b"\"\r\n\r\n");
    output.extend_from_slice(value);
    output.extend_from_slice(b"\r\n");
}

fn is_authentication_field(name: &str) -> bool {
    matches_ascii_case(
        name,
        &[
            "AWSAccessKeyId",
            "signature",
            "x-amz-algorithm",
            "x-amz-credential",
            "x-amz-date",
            "x-amz-signature",
            "x-amz-security-token",
        ],
    )
}

fn matches_ascii_case(value: &str, expected: &[&str]) -> bool {
    expected
        .iter()
        .any(|candidate| value.eq_ignore_ascii_case(candidate))
}

fn parse_boundary(content_type: &str) -> Result<String, BrowserPostError> {
    let mut cursor = 0;
    let media_type_end = content_type.find(';').unwrap_or(content_type.len());
    if !content_type[..media_type_end]
        .trim()
        .eq_ignore_ascii_case("multipart/form-data")
    {
        return Err(BrowserPostError::InvalidBoundary);
    }
    cursor += media_type_end;
    let mut boundary = None;
    while cursor < content_type.len() {
        cursor += 1;
        let rest = &content_type[cursor..];
        let parameter_end = rest.find(';').unwrap_or(rest.len());
        let parameter = rest[..parameter_end].trim();
        cursor += parameter_end;
        let Some((name, raw_value)) = parameter.split_once('=') else {
            continue;
        };
        if !name.trim().eq_ignore_ascii_case("boundary") {
            continue;
        }
        if boundary.is_some() {
            return Err(BrowserPostError::InvalidBoundary);
        }
        let raw_value = raw_value.trim();
        let value = if let Some(quoted) = raw_value
            .strip_prefix('"')
            .and_then(|value| value.strip_suffix('"'))
        {
            if quoted.contains(['"', '\\']) {
                return Err(BrowserPostError::InvalidBoundary);
            }
            quoted
        } else {
            raw_value
        };
        boundary = Some(value.to_owned());
    }
    let boundary = boundary.ok_or(BrowserPostError::InvalidBoundary)?;
    if boundary.is_empty()
        || boundary.len() > MAX_MULTIPART_BOUNDARY_BYTES
        || boundary.ends_with(' ')
        || !boundary.bytes().all(is_boundary_byte)
    {
        return Err(BrowserPostError::InvalidBoundary);
    }
    Ok(boundary)
}

fn is_boundary_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'\''
                | b'('
                | b')'
                | b'+'
                | b'_'
                | b','
                | b'-'
                | b'.'
                | b'/'
                | b':'
                | b'='
                | b'?'
                | b' '
        )
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}
