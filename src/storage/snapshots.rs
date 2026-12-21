use playdqmj1_core::proto::{KEY_ID_LEN, KeyId, League, Sha256};
use rusqlite::{Connection, params};
use std::fmt::Write;

use crate::error::ServerError;
use crate::storage::{LeaderboardEntry, LeaderboardSnapshots, LeagueLeaderboard};

const MAX_SNAPSHOT_ENTRIES: usize = 500;

pub(super) fn load_snapshots(conn: &Connection) -> Result<LeaderboardSnapshots, ServerError> {
    Ok(LeaderboardSnapshots {
        vanilla: load_league_board(conn, League::Vanilla)?,
        untested: load_league_board(conn, League::Untested)?,
    })
}

fn load_league_board(conn: &Connection, league: League) -> Result<LeagueLeaderboard, ServerError> {
    let mut stmt = conn.prepare(
        "SELECT r.key_id, p.nickname, r.rating, r.wins, r.losses, r.draws
         FROM league_ratings r
         JOIN players p ON p.key_id = r.key_id
         WHERE r.league = ?1
         ORDER BY r.rating DESC, r.wins DESC, r.key_id ASC
         LIMIT ?2",
    )?;
    let limit = i64::try_from(MAX_SNAPSHOT_ENTRIES).unwrap_or(500);
    let rows = stmt.query_map(params![i64::from(league.as_u8()), limit], |row| {
        let raw_id: Vec<u8> = row.get(0)?;
        let nickname: String = row.get(1)?;
        let rating: i32 = row.get(2)?;
        let wins: u32 = row.get(3)?;
        let losses: u32 = row.get(4)?;
        let draws: u32 = row.get(5)?;
        Ok((raw_id, nickname, rating, wins, losses, draws))
    })?;
    let mut entries = Vec::new();
    for item in rows {
        let (raw_id, nickname, rating, wins, losses, draws) = item?;
        if raw_id.len() == KEY_ID_LEN {
            let mut arr = [0u8; KEY_ID_LEN];
            arr.copy_from_slice(&raw_id);
            entries.push(LeaderboardEntry {
                key_id: KeyId(arr),
                nickname,
                rating,
                wins,
                losses,
                draws,
            });
        }
    }
    let etag = compute_etag(league, &entries);
    Ok(LeagueLeaderboard { entries, etag })
}

fn compute_etag(league: League, entries: &[LeaderboardEntry]) -> String {
    let mut h = Sha256::new();
    h.update(&[league.as_u8()]);
    for e in entries {
        h.update(e.key_id.as_bytes());
        h.update(&e.rating.to_le_bytes());
        h.update(&e.wins.to_le_bytes());
        h.update(&e.losses.to_le_bytes());
        h.update(&e.draws.to_le_bytes());
        h.update(e.nickname.as_bytes());
    }
    let digest = h.finalize();
    let mut out = String::with_capacity(34);
    out.push('"');
    for byte in &digest[..16] {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out.push('"');
    out
}
