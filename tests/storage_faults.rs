mod common;

use std::path::Path;
use std::time::{Duration, Instant};

use common::{Folder, TestResult};
use playdqmj1_core::proto::{KeyId, League, MatchEndReason, SignatureAlgorithm};
use playdqmj1_server::StorageLocation;
use playdqmj1_server::net::limits::ConnectionLimiter;
use playdqmj1_server::pvp::RatingOutcome;
use playdqmj1_server::storage::writer::{RETRY_BUDGET, WriterTiming};
use playdqmj1_server::storage::{MatchRecord, PlayerUpsert, StorageHandle};
use rusqlite::OptionalExtension;
use tokio::sync::oneshot;
use tokio::time::timeout;

const PATIENCE: Duration = Duration::from_secs(10);

fn open(folder: &Folder, max_page_count: u32) -> TestResult<StorageHandle> {
    open_with_batches_of(folder, max_page_count, Duration::from_millis(5))
}

fn open_with_batches_of(
    folder: &Folder,
    max_page_count: u32,
    batch: Duration,
) -> TestResult<StorageHandle> {
    let timing = WriterTiming {
        batch,
        recovery: Duration::from_millis(100),
    };
    let location = StorageLocation::File(folder.database());
    Ok(StorageHandle::spawn(
        &location,
        max_page_count,
        timing,
        4_096,
    )?)
}

fn player(seed: u16) -> PlayerUpsert {
    let alg = SignatureAlgorithm::Ed25519;
    let mut public_key = [7u8; 32];
    public_key[..2].copy_from_slice(&seed.to_le_bytes());
    PlayerUpsert {
        key_id: KeyId::derive(alg, &public_key),
        public_key,
        alg,
        nickname: format!("P{seed}"),
        seen_at_s: 100,
    }
}

fn result(match_id: u64, seeds: [u16; 2], at_s: u64) -> MatchRecord {
    MatchRecord {
        match_id,
        league: League::Vanilla,
        players: seeds.map(|seed| PlayerUpsert {
            seen_at_s: at_s,
            ..player(seed)
        }),
        winner_side: 0,
        end_reason: MatchEndReason::Knockout,
        turns: 1,
        winning_species: [Some(1), None, None],
        finished_at_s: at_s,
    }
}

fn play(store: &StorageHandle, match_id: u64) -> TestResult<oneshot::Receiver<RatingOutcome>> {
    Ok(store.try_record_match(result(match_id, [1, 2], 200))?)
}

async fn with_two_players(folder: &Folder) -> TestResult<StorageHandle> {
    let store = open(folder, 65_536)?;
    for seed in [1, 2] {
        store.try_upsert_player(player(seed))?;
    }
    store.flush().await?;
    Ok(store)
}

async fn wait_until(reached: impl Fn() -> bool) -> TestResult {
    timeout(PATIENCE, async {
        while !reached() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await?;
    Ok(())
}

async fn play_through_one_refusal(
    store: &StorageHandle,
    external: &rusqlite::Connection,
    match_id: u64,
) -> TestResult<RatingOutcome> {
    external.execute_batch("BEGIN IMMEDIATE")?;
    let refusals = store.error_count();
    let receipt = play(store, match_id)?;
    wait_until(|| store.error_count() > refusals).await?;
    external.execute_batch("COMMIT")?;
    Ok(receipt.await?)
}

fn first_seen(conn: &rusqlite::Connection, seed: u16) -> TestResult<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT first_seen_s FROM players WHERE key_id = ?1",
            [player(seed).key_id.as_bytes().as_slice()],
            |row| row.get(0),
        )
        .optional()?)
}

fn wal_bytes(database: &Path) -> TestResult<u64> {
    let mut path = database.as_os_str().to_owned();
    path.push("-wal");
    Ok(std::fs::metadata(path)?.len())
}

#[tokio::test]
async fn a_two_second_external_lock_keeps_the_result() -> TestResult {
    let folder = Folder::new()?;
    let store = with_two_players(&folder).await?;
    let external = folder.lock_database()?;
    let receipt = play(&store, 1)?;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(store.is_stale());
    external.execute_batch("COMMIT")?;
    assert_eq!(receipt.await?.p0_delta, 16);
    store.flush().await?;
    assert!(!store.is_stale());
    assert_eq!(store.snapshots().vanilla.ranked_matches, 1);
    store.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_lasting_lock_releases_waiters_and_storage_recovers() -> TestResult {
    let folder = Folder::new()?;
    let store = with_two_players(&folder).await?;
    let external = folder.lock_database()?;
    let refused = Instant::now();
    assert!(play(&store, 1)?.await.is_err());
    assert!(refused.elapsed() < Duration::from_secs(10));
    let next = Instant::now();
    let refusals = store.error_count();
    assert!(play(&store, 2)?.await.is_err());
    assert_eq!(store.error_count(), refusals + 1);
    assert!(next.elapsed() < Duration::from_secs(5));
    external.execute_batch("COMMIT")?;
    assert_eq!(play(&store, 3)?.await?.p0_delta, 16);
    store.flush().await?;
    assert!(!store.is_stale());
    assert_eq!(store.snapshots().vanilla.ranked_matches, 1);
    store.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_short_lock_after_a_recovered_outage_keeps_the_result() -> TestResult {
    let folder = Folder::new()?;
    let store = with_two_players(&folder).await?;
    let external = folder.lock_database()?;
    assert!(play(&store, 1)?.await.is_err());
    external.execute_batch("COMMIT")?;
    wait_until(|| !store.is_stale()).await?;
    let outcome = play_through_one_refusal(&store, &external, 2).await?;
    assert_eq!(outcome.p0_delta, 16);
    store.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn each_outage_gets_the_whole_retry_budget() -> TestResult {
    let folder = Folder::new()?;
    let store = with_two_players(&folder).await?;
    let external = rusqlite::Connection::open(folder.database())?;
    let outcome = play_through_one_refusal(&store, &external, 1).await?;
    assert_eq!(outcome.p0_delta, 16);
    tokio::time::sleep(RETRY_BUDGET).await;
    play_through_one_refusal(&store, &external, 2).await?;
    store.flush().await?;
    assert_eq!(store.snapshots().vanilla.ranked_matches, 2);
    store.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_write_refused_for_lack_of_space_is_retried() -> TestResult {
    let folder = Folder::new()?;
    let store = open(&folder, 256)?;
    let external = rusqlite::Connection::open(folder.database())?;
    external.execute_batch(
        "CREATE TABLE padding (bytes BLOB);
         CREATE TRIGGER fill AFTER INSERT ON matches
         BEGIN INSERT INTO padding VALUES (zeroblob(4 * 1024 * 1024)); END;",
    )?;
    let receipt = play(&store, 1)?;
    wait_until(|| store.error_count() > 0).await?;
    external.execute_batch("DROP TRIGGER fill")?;
    assert_eq!(receipt.await?.p0_delta, 16);
    store.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn results_commit_at_once_and_reloads_follow_the_interval() -> TestResult {
    let folder = Folder::new()?;
    let store = open_with_batches_of(&folder, 65_536, Duration::from_secs(3_600))?;
    timeout(PATIENCE, play(&store, 1)?).await??;
    store.flush().await?;
    let published = store.snapshots().generation;
    for match_id in 2..=3 {
        timeout(PATIENCE, play(&store, match_id)?).await??;
    }
    assert_eq!(store.snapshots().generation, published);
    store.flush().await?;
    let reloaded = store.snapshots();
    assert_eq!(reloaded.generation, published.wrapping_add(1));
    assert_eq!(reloaded.vanilla.ranked_matches, 3);
    store.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_result_registers_players_whose_login_was_lost() -> TestResult {
    let folder = Folder::new()?;
    let store = open(&folder, 65_536)?;
    assert_eq!(play(&store, 1)?.await?.p0_delta, 16);
    store.flush().await?;
    let standings = store.snapshots();
    let names: Vec<_> = standings
        .vanilla
        .entries
        .iter()
        .map(|entry| entry.nickname.as_str())
        .collect();
    assert_eq!(names, ["P1", "P2"]);
    store.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn the_journal_shrinks_after_a_long_reader() -> TestResult {
    const LIMIT: u64 = 16 * 1024 * 1024;
    let folder = Folder::new()?;
    let store = with_two_players(&folder).await?;
    let reader = rusqlite::Connection::open(folder.database())?;
    reader.execute_batch("BEGIN; SELECT COUNT(*) FROM players;")?;
    let writer = rusqlite::Connection::open(folder.database())?;
    writer.execute_batch(
        "PRAGMA wal_autocheckpoint = 0;
         CREATE TABLE padding (bytes BLOB);
         INSERT INTO padding VALUES (zeroblob(20 * 1024 * 1024));
         DROP TABLE padding;",
    )?;
    assert!(wal_bytes(&folder.database())? > LIMIT);
    reader.execute_batch("COMMIT")?;
    for match_id in 1..=3 {
        play(&store, match_id)?.await?;
    }
    assert!(wal_bytes(&folder.database())? <= LIMIT);
    store.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn pruning_spares_connected_players() -> TestResult {
    let folder = Folder::new()?;
    let store = open(&folder, 64)?;
    let online = ConnectionLimiter::new(8, 8, 1);
    store.protect_connected(online.clone());
    let leases = [1, 2].map(|seed| online.try_acquire_key(player(seed).key_id));
    assert!(leases.iter().all(Option::is_some));
    for seed in 1..=1_200 {
        store.try_upsert_player(player(seed))?;
        if seed % 100 == 0 {
            store.flush().await?;
        }
    }
    let external = rusqlite::Connection::open(folder.database())?;
    for seed in [1, 2] {
        assert_eq!(first_seen(&external, seed)?, Some(100));
    }
    assert_eq!(first_seen(&external, 3)?, None);
    assert_eq!(play(&store, 1)?.await?.p0_delta, 16);
    drop(leases);
    store.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn pruning_spares_players_named_by_a_queued_result() -> TestResult {
    let folder = Folder::new()?;
    let store = open(&folder, 64)?;
    store.protect_connected(ConnectionLimiter::new(8, 8, 1));
    for seed in 1..=3 {
        store.try_upsert_player(player(seed))?;
    }
    store.flush().await?;
    let external = rusqlite::Connection::open(folder.database())?;
    external.execute_batch(
        "CREATE TABLE padding (bytes BLOB);
         INSERT INTO padding VALUES (zeroblob(180 * 1024));",
    )?;
    assert_eq!(play(&store, 1)?.await?.p0_delta, 16);
    for seed in [1, 2] {
        assert_eq!(first_seen(&external, seed)?, Some(100));
    }
    assert_eq!(first_seen(&external, 3)?, None);
    store.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn throwaway_players_never_fill_the_database() -> TestResult {
    const DAY: u64 = 86_400;
    let just_now = playdqmj1_server::auth::unix_timestamp_secs() - 1;
    let folder = Folder::new()?;
    let store = open(&folder, 256)?;
    store.protect_connected(ConnectionLimiter::new(8, 8, 1));
    for seen_at_s in [100, 100 + DAY] {
        for seed in [1, 2] {
            let login = player(seed);
            store.try_upsert_player(PlayerUpsert { seen_at_s, ..login })?;
        }
    }
    play(&store, 1)?.await?;
    let mut match_id = 1;
    for pair in 1..=1_500 {
        let throwaways = [2 * pair + 1, 2 * pair + 2];
        for _ in 0..10 {
            match_id += 1;
            drop(store.try_record_match(result(match_id, throwaways, just_now))?);
        }
        if pair % 100 == 0 {
            store.flush().await?;
        }
    }
    assert_eq!(store.error_count(), 0);
    let external = rusqlite::Connection::open(folder.database())?;
    let wins: u32 = external.query_row(
        "SELECT wins FROM league_ratings WHERE key_id = ?1",
        [player(1).key_id.as_bytes().as_slice()],
        |row| row.get(0),
    )?;
    assert_eq!(wins, 1);
    store.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn players_removed_before_a_refused_batch_leave_the_published_standings() -> TestResult {
    let folder = Folder::new()?;
    let store = open(&folder, 64)?;
    store.protect_connected(ConnectionLimiter::new(8, 8, 1));
    play(&store, 1)?.await?;
    store.flush().await?;
    assert_eq!(store.snapshots().vanilla.ranked_players, 2);
    let external = rusqlite::Connection::open(folder.database())?;
    external.execute_batch(
        "CREATE TABLE padding (bytes BLOB);
         INSERT INTO padding VALUES (zeroblob(160 * 1024));
         CREATE TRIGGER fill AFTER INSERT ON players
         BEGIN INSERT INTO padding VALUES (zeroblob(4 * 1024 * 1024)); END;",
    )?;
    store.try_upsert_player(player(3))?;
    wait_until(|| store.error_count() > 0).await?;
    external.execute_batch("DROP TRIGGER fill")?;
    wait_until(|| store.snapshots().vanilla.entries.is_empty()).await?;
    assert_eq!(store.snapshots().vanilla.ranked_players, 0);
    assert!(first_seen(&external, 3)?.is_some());
    store.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn standings_that_cannot_be_read_are_reported() -> TestResult {
    let folder = Folder::new()?;
    let store = with_two_players(&folder).await?;
    let external = rusqlite::Connection::open(folder.database())?;
    let rename =
        |name: &str| external.execute(&format!("UPDATE players SET nickname = {name}"), []);
    rename("x'FF'")?;
    assert_eq!(play(&store, 1)?.await?.p0_delta, 16);
    store.flush().await?;
    assert_eq!(store.snapshots().vanilla.ranked_matches, 0);
    assert!(store.error_count() > 0);
    assert!(store.is_stale());
    rename("'P'")?;
    wait_until(|| !store.is_stale()).await?;
    assert_eq!(store.snapshots().vanilla.ranked_matches, 1);
    store.shutdown().await?;
    Ok(())
}
