use std::time::SystemTime;

use aws_sigv4::{
    http_request::{
        PayloadChecksumKind, PercentEncodingMode, SignableBody, SignableRequest, SigningSettings,
        UriPathNormalizationMode, sign,
    },
    sign::v4::{self, calculate_signature, generate_signing_key},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use hmac::{Hmac, Mac};
use http::{HeaderMap, HeaderName, HeaderValue, Method, Uri, header::AUTHORIZATION};
use sha1::Sha1;
use time::OffsetDateTime;

use crate::{SigningCredentials, SigningError};

const X_AMZ_CONTENT_SHA256: &str = "x-amz-content-sha256";

/// Authentication family used by an S3 browser POST policy.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PostPolicySignatureVersion {
    /// Legacy S3 POST authentication using HMAC-SHA1.
    V2,
    /// Current S3 POST authentication using AWS Signature Version 4.
    V4,
}

/// Non-secret form fields produced while signing an S3 browser POST policy.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PostPolicyAuthentication {
    pub access_key_id: String,
    pub session_token: Option<String>,
    pub algorithm: Option<String>,
    pub credential: Option<String>,
    pub date: Option<String>,
    pub signature: String,
}

/// Signs the base64-encoded S3 POST policy with the request's credential snapshot.
///
/// The returned values are safe to place in the multipart form. The secret access
/// key never leaves this module.
///
/// # Errors
///
/// Returns [`SigningError`] if the HMAC implementation rejects the credential key.
pub fn s3_post_policy_authentication(
    base64_policy: &[u8],
    version: PostPolicySignatureVersion,
    region: &str,
    credentials: &SigningCredentials,
    now: SystemTime,
) -> Result<PostPolicyAuthentication, SigningError> {
    let identity = credentials.identity();
    let access_key_id = identity.access_key_id().to_owned();
    let session_token = identity.session_token().map(str::to_owned);

    match version {
        PostPolicySignatureVersion::V2 => {
            let mut mac = Hmac::<Sha1>::new_from_slice(identity.secret_access_key().as_bytes())
                .map_err(|error| SigningError::PostPolicy(error.to_string()))?;
            mac.update(base64_policy);
            Ok(PostPolicyAuthentication {
                access_key_id,
                session_token,
                algorithm: None,
                credential: None,
                date: None,
                signature: BASE64_STANDARD.encode(mac.finalize().into_bytes()),
            })
        }
        PostPolicySignatureVersion::V4 => {
            let timestamp = OffsetDateTime::from(now);
            let date = format!(
                "{:04}{:02}{:02}",
                timestamp.year(),
                u8::from(timestamp.month()),
                timestamp.day()
            );
            let date_time = format!(
                "{date}T{:02}{:02}{:02}Z",
                timestamp.hour(),
                timestamp.minute(),
                timestamp.second()
            );
            let credential = format!("{access_key_id}/{date}/{region}/s3/aws4_request");
            let signing_key = generate_signing_key(identity.secret_access_key(), now, region, "s3");
            Ok(PostPolicyAuthentication {
                access_key_id,
                session_token,
                algorithm: Some("AWS4-HMAC-SHA256".to_owned()),
                credential: Some(credential),
                date: Some(date_time),
                signature: calculate_signature(signing_key, base64_policy),
            })
        }
    }
}

/// Replaces inbound authentication with an STS-backed S3 `SigV4` header signature.
///
/// # Errors
///
/// Returns [`SigningError`] when headers cannot be canonicalized, the payload
/// mode cannot be safely re-signed, or the signer rejects the request.
pub fn sign_s3_request(
    method: &Method,
    uri: &Uri,
    headers: &mut HeaderMap,
    region: &str,
    credentials: &SigningCredentials,
    now: SystemTime,
) -> Result<(), SigningError> {
    let signed_headers = s3_signing_headers(method, uri, headers, region, credentials, now)?;
    headers.remove(AUTHORIZATION);
    headers.remove("x-amz-date");
    headers.remove("x-amz-security-token");

    for (name, value) in signed_headers {
        headers.insert(name, value);
    }

    Ok(())
}

/// Computes only the headers `SigV4` needs to replace, leaving the input map untouched.
///
/// This is used by proxies such as Pingora that maintain metadata alongside their
/// underlying `HeaderMap` and therefore require mutations through their own API.
///
/// # Errors
///
/// Returns [`SigningError`] under the same conditions as [`sign_s3_request`].
pub fn s3_signing_headers(
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    region: &str,
    credentials: &SigningCredentials,
    now: SystemTime,
) -> Result<Vec<(HeaderName, HeaderValue)>, SigningError> {
    let signable_body = signable_body(method, headers)?;

    let identity = credentials.identity().clone().into();
    let mut settings = SigningSettings::default();
    settings.percent_encoding_mode = PercentEncodingMode::Single;
    settings.payload_checksum_kind = PayloadChecksumKind::XAmzSha256;
    settings.uri_path_normalization_mode = UriPathNormalizationMode::Disabled;
    let signing_params = v4::SigningParams::builder()
        .identity(&identity)
        .region(region)
        .name("s3")
        .time(now)
        .settings(settings)
        .build()
        .map_err(|error| SigningError::SigV4(error.to_string()))?
        .into();

    let uri = uri.to_string();
    let header_pairs = headers
        .iter()
        .filter(|(name, _)| {
            !matches!(
                name.as_str(),
                "authorization" | "x-amz-date" | "x-amz-security-token"
            )
        })
        .map(|(name, value)| {
            std::str::from_utf8(value.as_bytes())
                .map(|value| (name.as_str(), value))
                .map_err(|_| SigningError::NonTextHeader)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let signable_request = SignableRequest::new(
        method.as_str(),
        uri,
        header_pairs.into_iter(),
        signable_body,
    )
    .map_err(|error| SigningError::SigV4(error.to_string()))?;
    let (instructions, _) = sign(signable_request, &signing_params)
        .map_err(|error| SigningError::SigV4(error.to_string()))?
        .into_parts();
    let (signed_headers, query_params) = instructions.into_parts();
    debug_assert!(query_params.is_empty());

    signed_headers
        .into_iter()
        .map(|header| {
            let name = HeaderName::from_static(header.name());
            let mut value = HeaderValue::from_str(header.value())
                .map_err(|error| SigningError::SigV4(error.to_string()))?;
            value.set_sensitive(header.sensitive());
            Ok((name, value))
        })
        .collect()
}

fn signable_body(
    method: &Method,
    headers: &HeaderMap,
) -> Result<SignableBody<'static>, SigningError> {
    let mut values = headers.get_all(X_AMZ_CONTENT_SHA256).iter();
    let Some(value) = values.next() else {
        return if matches!(*method, Method::GET | Method::HEAD | Method::DELETE) {
            Ok(SignableBody::empty())
        } else {
            Ok(SignableBody::UnsignedPayload)
        };
    };
    if values.next().is_some() {
        return Err(SigningError::AmbiguousPayloadHash);
    }
    let value = std::str::from_utf8(value.as_bytes()).map_err(|_| SigningError::NonTextHeader)?;

    match value {
        "UNSIGNED-PAYLOAD" => Ok(SignableBody::UnsignedPayload),
        "STREAMING-UNSIGNED-PAYLOAD-TRAILER" => Ok(SignableBody::StreamingUnsignedPayloadTrailer),
        value if value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()) => {
            Ok(SignableBody::Precomputed(value.to_ascii_lowercase()))
        }
        unsupported => Err(SigningError::UnsupportedPayloadMode(unsupported.to_owned())),
    }
}
