use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use sha2::{Digest, Sha256};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

pub(super) type Result<T> = std::result::Result<T, Problem>;
pub(super) const SHARED: &str = "public, max-age=0, s-maxage=5, must-revalidate";
pub(super) const PRIVATE: &str = "private, no-store";

#[derive(Debug, Clone, Copy)]
pub(super) struct Problem(pub StatusCode, pub &'static str);

impl Problem {
    pub const INVALID: Self = Self(StatusCode::BAD_REQUEST, "invalid-query");
    pub const EXPIRED: Self = Self(StatusCode::CONFLICT, "cursor-expired");
    pub const UNAVAILABLE: Self = Self(StatusCode::SERVICE_UNAVAILABLE, "unavailable");
    pub const INTERNAL: Self = Self(StatusCode::INTERNAL_SERVER_ERROR, "internal-error");
}

impl IntoResponse for Problem {
    fn into_response(self) -> Response {
        let Self(status, kind) = self;
        let doc = serde_json::json!({
            "type": format!("https://play.dqmj1.wiki/problems/{kind}"),
            "title": status.canonical_reason().unwrap_or("Request failed"),
            "status": status.as_u16(),
        });
        let mut res = (
            status,
            [
                (header::CONTENT_TYPE, "application/problem+json"),
                (header::CACHE_CONTROL, PRIVATE),
            ],
            doc.to_string(),
        )
            .into_response();
        if status == StatusCode::METHOD_NOT_ALLOWED {
            res.headers_mut()
                .insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
        }
        res
    }
}

pub(super) fn allow_cross_origin(headers: &mut HeaderMap) {
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    headers.insert(
        header::ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static("ETag, RateLimit, RateLimit-Policy, Retry-After"),
    );
}

pub(super) fn utc(seconds: u64) -> Result<String> {
    let value = i64::try_from(seconds).map_err(|_| Problem::INTERNAL)?;
    OffsetDateTime::from_unix_timestamp(value)
        .map_err(|_| Problem::INTERNAL)?
        .format(&Rfc3339)
        .map_err(|_| Problem::INTERNAL)
}

#[derive(Debug, Clone)]
pub(super) struct Document {
    bytes: Bytes,
    etag: HeaderValue,
}

pub(super) fn hex128(bytes: [u8; 16]) -> String {
    format!("{:032x}", u128::from_be_bytes(bytes))
}

pub(super) fn hex256(bytes: &[u8; 32]) -> String {
    let mut text = String::with_capacity(2 * bytes.len());
    for half in bytes.as_chunks::<16>().0 {
        text.push_str(&hex128(*half));
    }
    text
}

impl Document {
    pub fn json(value: &impl Serialize) -> Result<Self> {
        let bytes = serde_json::to_vec(value).map_err(|err| {
            tracing::error!(error = %err, "failed to encode API response");
            Problem::INTERNAL
        })?;
        Self::new(bytes.into())
    }

    pub fn new(bytes: Bytes) -> Result<Self> {
        let digest: [u8; 32] = Sha256::digest(&bytes).into();
        let tag = hex128(*digest.first_chunk().ok_or(Problem::INTERNAL)?);
        let etag = HeaderValue::from_str(&format!("\"{tag}\"")).map_err(|_| Problem::INTERNAL)?;
        Ok(Self { bytes, etag })
    }

    pub fn respond(&self, request: &HeaderMap, policy: &'static str) -> Response {
        let matches = policy != PRIVATE
            && request
                .get_all(header::IF_NONE_MATCH)
                .iter()
                .any(|v| matches_tag(v.as_bytes(), self.etag.as_bytes()));
        let mut res = if matches {
            StatusCode::NOT_MODIFIED.into_response()
        } else {
            let mut res = Response::new(Body::from(self.bytes.clone()));
            res.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            );
            res
        };
        res.headers_mut().insert(header::ETAG, self.etag.clone());
        res.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static(policy));
        res
    }
}

pub fn matches_tag(mut list: &[u8], etag: &[u8]) -> bool {
    if list.trim_ascii() == b"*" {
        return true;
    }
    let mut found = false;
    while !list.is_empty() {
        list = list.trim_ascii_start();
        if let Some(rest) = list.strip_prefix(b",") {
            list = rest;
            continue;
        }
        if list.is_empty() {
            break;
        }
        let tag = list.strip_prefix(b"W/").unwrap_or(list);
        let Some(quoted) = tag.strip_prefix(b"\"") else {
            return false;
        };
        let Some(end) = quoted.iter().position(|&b| b == b'"') else {
            return false;
        };
        found |= tag.get(..end + 2) == Some(etag);
        list = quoted[end + 1..].trim_ascii_start();
        if !list.is_empty() && !list.starts_with(b",") {
            return false;
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn conditional_request_lists_use_weak_comparison() {
        for s in ["*", r#""foo,bar", W/"ok""#, r#""ok", "abc""#] {
            assert!(matches_tag(s.as_bytes(), b"\"ok\""));
        }
        for s in ["ok", "W/ok", r#""ok"trailing"#, r#""abc""#, r#""a,"ok""#] {
            assert!(!matches_tag(s.as_bytes(), b"\"ok\""));
        }
    }
}
