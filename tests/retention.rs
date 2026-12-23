mod common;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::time::Duration;

use common::{Folder, TestResult};
use playdqmj1_core::proto::{KeyId, League, MatchEndReason, SignatureAlgorithm};
use playdqmj1_server::StorageLocation;
use playdqmj1_server::auth::unix_timestamp_secs;
use playdqmj1_server::net::limits::ConnectionLimiter;
use playdqmj1_server::storage::writer::WriterTiming;
use playdqmj1_server::storage::{LongestPlay, MatchRecord, PlayerUpsert, StorageHandle};

const MONTH: Duration = Duration::from_hours(30 * 24);

fn open(folder: &Folder) -> TestResult<StorageHandle> {
    let timing = WriterTiming {
        batch: Duration::from_millis(5),
        recovery: Duration::from_millis(20),
        retention: MONTH,
        longest_play: LongestPlay {
            queue: Duration::from_mins(150),
            room: Duration::from_mins(2_416),
        },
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
    folder.record_days(30, unix_timestamp_secs())?;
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

#[tokio::test]
async fn a_wrong_clock_leaves_no_wrong_login_date() -> TestResult {
    let folder = Folder::new()?;
    let store = open(&folder)?;
    let today = unix_timestamp_secs();
    folder.record_days(0, today)?;
    let login = |seen_at_s| PlayerUpsert {
        seen_at_s,
        ..player(1, 0)
    };
    let database = rusqlite::Connection::open(folder.database())?;
    let last_seen = || -> TestResult<u64> {
        let query = "SELECT last_seen_s FROM players";
        Ok(u64::try_from(
            database.query_row(query, [], |row| row.get::<_, i64>(0))?,
        )?)
    };
    let credible = today + 2 * 86_400;
    for (clock, stored) in [
        (today + 60, today + 60),
        (today - 400 * 86_400, today + 60),
        (today + 400 * 86_400, credible),
    ] {
        store.try_upsert_player(login(clock))?.await?;
        assert_eq!(last_seen()?, stored);
    }
    let future = i64::try_from(credible + 1)?;
    database.execute("UPDATE players SET last_seen_s = ?1", [future])?;
    store.try_upsert_player(login(today + 120))?.await?;
    assert_eq!(last_seen()?, today + 120);
    database.execute("DELETE FROM players", [])?;
    let players = [login(today + 400 * 86_400), login(0)];
    let record = MatchRecord {
        match_id: 1,
        league: League::Vanilla,
        players,
        winner_side: 0,
        end_reason: MatchEndReason::Knockout,
        turns: 1,
        winning_species: [Some(1), None, None],
        finished_at_s: 1,
    };
    store.try_record_match(record)?.await?;
    assert_eq!(last_seen()?, credible);
    store.shutdown().await?;
    Ok(())
}

const CROWD: u32 = 1_500;

fn member_of_crowd(number: u32) -> PlayerUpsert {
    let mut public_key = [0xA5; 32];
    public_key[..4].copy_from_slice(&number.wrapping_mul(0x9E37_79B1).to_le_bytes());
    let alg = SignatureAlgorithm::Ed25519;
    let stays = number.is_multiple_of(10);
    PlayerUpsert {
        key_id: KeyId::derive(alg, &public_key),
        public_key,
        alg,
        nickname: format!("{number:05}-crowd"),
        seen_at_s: unix_timestamp_secs() - if stays { 29 } else { 31 } * 86_400,
    }
}

async fn store_crowd(store: &StorageHandle) -> TestResult {
    for number in 0..CROWD {
        let players = [number, (number * 7 + 3) % CROWD].map(member_of_crowd);
        let record = MatchRecord {
            match_id: u64::from(number) + 1,
            league: League::Untested,
            players,
            winner_side: 0,
            end_reason: MatchEndReason::Knockout,
            turns: 1,
            winning_species: [Some(1), None, None],
            finished_at_s: 1,
        };
        store.try_record_match(record)?.await?;
    }
    Ok(())
}

fn crowd_found_in(path: &Path) -> TestResult<BTreeMap<u32, usize>> {
    let mut secrets = HashMap::new();
    for number in 0..CROWD {
        let player = member_of_crowd(number);
        for secret in [
            player.key_id.as_bytes().as_slice(),
            &player.public_key,
            player.nickname.as_bytes(),
        ] {
            secrets.insert(secret[..8].to_vec(), number);
        }
    }
    let bytes = std::fs::read(path)?;
    let found: BTreeSet<_> = bytes
        .windows(8)
        .filter_map(|window| Some((*secrets.get(window)?, window)))
        .collect();
    let mut traces = BTreeMap::new();
    for (number, _) in found {
        *traces.entry(number).or_default() += 1;
    }
    Ok(traces)
}

#[tokio::test]
async fn an_erased_player_leaves_no_trace_and_its_opponents_keep_their_matches() -> TestResult {
    let folder = Folder::new()?;
    let store = open(&folder)?;
    store_crowd(&store).await?;
    let journal = folder.path().join("state.sqlite3-wal");
    assert!(std::fs::metadata(&journal)?.len() > 0);
    folder.record_days(30, unix_timestamp_secs())?;
    store.protect_connected(ConnectionLimiter::new(8, 8, 1));
    let emptied = || std::fs::metadata(&journal).is_ok_and(|file| file.len() == 0);
    common::wait_until(emptied).await?;
    let database = rusqlite::Connection::open(folder.database())?;
    let copy = folder.path().join("copy.sqlite3");
    database.execute("VACUUM INTO ?1", [copy.to_str().ok_or("path")?])?;
    let kept = || (0..CROWD).step_by(10).map(|number| (number, 3)).collect();
    assert_eq!(crowd_found_in(&folder.database())?, kept());
    assert_eq!(crowd_found_in(&copy)?, kept());
    assert_eq!(crowd_found_in(&journal)?, BTreeMap::new());
    let mut rows = database.prepare("SELECT match_id, p0_key_id, p1_key_id FROM matches")?;
    let mut rows = rows.query([])?;
    let mut matches = 0;
    while let Some(row) = rows.next()? {
        let number = row.get::<_, u32>(0)? - 1;
        for (column, number) in [(1, number), (2, (number * 7 + 3) % CROWD)] {
            let shown = match number % 10 {
                0 => *member_of_crowd(number).key_id.as_bytes(),
                _ => [0; 16],
            };
            assert_eq!(row.get::<_, [u8; 16]>(column)?, shown);
        }
        matches += 1;
    }
    assert_eq!(matches, CROWD);
    store.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn an_erasure_that_always_fails_does_not_delay_the_recovery() -> TestResult {
    let folder = Folder::new()?;
    let store = open(&folder)?;
    let [absent, recent] = [(1, 31), (2, 29)].map(|(seed, days)| player(seed, days));
    let record = MatchRecord {
        match_id: 1,
        league: League::Vanilla,
        players: [absent, recent],
        winner_side: 0,
        end_reason: MatchEndReason::Knockout,
        turns: 1,
        winning_species: [Some(1), None, None],
        finished_at_s: 1,
    };
    store.try_record_match(record.clone())?.await?;
    rusqlite::Connection::open(folder.database())?.execute_batch(
        "CREATE TRIGGER refuse BEFORE DELETE ON league_ratings
         BEGIN SELECT length(hex(randomblob(4000000))); SELECT RAISE(ABORT, 'refused'); END;",
    )?;
    folder.record_days(30, unix_timestamp_secs())?;
    store.protect_connected(ConnectionLimiter::new(8, 8, 1));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(store.try_record_match(record)?.await.is_err());
    assert!(store.is_stale());
    common::wait_until(|| !store.is_stale()).await?;
    let database = rusqlite::Connection::open(folder.database())?;
    let players: i64 = database.query_row("SELECT COUNT(*) FROM players", [], |row| row.get(0))?;
    assert_eq!(players, 2);
    store.shutdown().await?;
    Ok(())
}
