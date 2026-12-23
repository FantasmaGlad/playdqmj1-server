use std::time::Instant;

use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use playdqmj1_core::proto::seed_commitment;
use serde::Serialize;

use crate::api::response::{Document, Problem, Result, SHARED, hex256};
use crate::storage::StorageHandle;

const MAX_MATCH_ID: u64 = (1 << 53) - 1;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PublishedSeed {
    match_id: u64,
    seed: String,
    commitment: String,
}

pub(super) fn requested_match(path: &str) -> Option<u64> {
    let digits = path
        .strip_prefix("/api/v1/matches/")?
        .strip_suffix("/seed")?;
    if digits.starts_with('0') || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok().filter(|&id| id <= MAX_MATCH_ID)
}

pub(super) fn respond(
    match_id: u64,
    headers: &HeaderMap,
    storage: &StorageHandle,
) -> Result<Response> {
    let published = storage.seed_keys().published(match_id, Instant::now());
    let seed = published
        .map_err(|_| Problem::INTERNAL)?
        .ok_or(Problem(StatusCode::NOT_FOUND, "not-found"))?;
    Ok(Document::json(&PublishedSeed {
        match_id,
        seed: hex256(&seed),
        commitment: hex256(&seed_commitment(match_id, &seed)),
    })?
    .respond(headers, SHARED))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_match_is_named_by_one_path_only() {
        for (number, expected) in [
            ("1", Some(1)),
            ("9007199254740991", Some(MAX_MATCH_ID)),
            ("9007199254740992", None),
            ("18446744073709551616", None),
            ("0", None),
            ("01", None),
            ("+1", None),
            ("-1", None),
            ("1/", None),
            ("%31", None),
            ("", None),
        ] {
            let path = format!("/api/v1/matches/{number}/seed");
            assert_eq!(requested_match(&path), expected, "{number}");
        }
        assert_eq!(requested_match("/api/v1/matches/1"), None);
        assert_eq!(requested_match("/api/v1/matches/seed"), None);
    }
}
