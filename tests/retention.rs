mod common;

use std::time::Duration;

use common::{Folder, TestResult};
use playdqmj1_core::proto::{KeyId, League, MatchEndReason, SignatureAlgorithm};
use playdqmj1_server::StorageLocation;
use playdqmj1_server::auth::unix_timestamp_secs;
use playdqmj1_server::net::limits::ConnectionLimiter;
use playdqmj1_server::storage::writer::WriterTiming;
use playdqmj1_server::storage::{MatchRecord, PlayerUpsert, StorageHandle};

const MONTH: Duration = Duration::from_hours(30 * 24);

fn open(folder: &Folder) -> TestResult<StorageHandle> {
    let timing = WriterTiming {
        batch: Duration::from_millis(5),
        recovery: Duration::from_millis(20),
        retention: MONTH,
    };
    let location = StorageLocation::File(folder.database());
    Ok(StorageHandle::spawn(&location, 4_096, timing, 64)?)
}

fn player(seed: u8, days_ago: u64) -> PlayerUpsert {
    let alg = SignatureAlgorithm::Ed25519;
    let public_key = [seed; 32];
    PlayerUpsert {
        key_id: KeyId::derive(alg, &public_key),
        public_key,
        alg,
        nickname: format!("P{seed}"),
        seen_at_s: unix_timestamp_secs() - days_ago * 86_400,
    }
}

#[tokio::test]
async fn a_player_absent_for_too_long_is_erased_with_its_ratings() -> TestResult {
    let folder = Folder::new()?;
    let store = open(&folder)?;
    let [absent, connected, unranked, recent] =
        [(1, 31), (2, 31), (3, 31), (4, 29)].map(|(seed, days)| player(seed, days));
    for login in [&absent, &connected, &unranked, &recent] {
        store.try_upsert_player(login.clone())?;
    }
    for (match_id, players) in [
        (1, [absent.clone(), recent.clone()]),
        (2, [connected.clone(), recent.clone()]),
    ] {
        let record = MatchRecord {
            match_id,
            league: League::Vanilla,
            players,
            winner_side: 0,
            end_reason: MatchEndReason::Knockout,
            turns: 1,
            winning_species: [Some(1), None, None],
            finished_at_s: 1,
        };
        store.try_record_match(record)?.await?;
    }
    store.flush().await?;
    let board = &store.snapshots().vanilla;
    assert_eq!((board.ranked_players, board.ranked_matches), (3, 2));
    let mut editions = store.subscribe();
    editions.mark_unchanged();
    let online = ConnectionLimiter::new(8, 8, 1);
    let _lease = online.try_acquire_key(connected.key_id).ok_or("lease")?;
    store.protect_connected(online);
    tokio::time::timeout(common::PATIENCE, editions.changed()).await??;
    let board = &store.snapshots().vanilla;
    let names: Vec<_> = board.entries.iter().map(|entry| entry.key_id).collect();
    assert_eq!(names, [connected.key_id, recent.key_id]);
    assert_eq!((board.ranked_players, board.ranked_matches), (2, 1));
    let back = store.try_upsert_player(player(1, 0))?;
    assert_eq!(back.await?, [None, None]);
    let known = store.try_upsert_player(recent)?;
    assert!(known.await?[0].is_some());
    store.shutdown().await?;
    let database = rusqlite::Connection::open(folder.database())?;
    let left: i64 = database.query_row("SELECT COUNT(*) FROM players", [], |row| row.get(0))?;
    assert_eq!(left, 3);
    Ok(())
}
