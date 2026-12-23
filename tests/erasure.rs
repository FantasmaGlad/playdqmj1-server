mod common;

use std::time::Duration;

use common::client::Client;
use common::{Folder, PATIENCE, TestResult, metric, rules, test_config};
use ed25519_dalek::SigningKey;
use playdqmj1_core::proto::{KeyId, SignatureAlgorithm};
use playdqmj1_server::auth::unix_timestamp_secs;
use playdqmj1_server::storage::PlayerUpsert;
use playdqmj1_server::storage::schema::configure_and_migrate;
use playdqmj1_server::{ServerConfig, ServerInstance, StorageLocation};
use rusqlite::{Connection, params};
use tokio::time::timeout;

const DAY: u64 = 86_400;
const HOUR: u64 = 3_600;
const POSTPONED_BY_CLOCK: &str = "playdqmj1_erasures_postponed_total{cause=\"clock\"}";
const POSTPONED_BY_STORAGE: &str = "playdqmj1_erasures_postponed_total{cause=\"storage\"}";

fn database_with(absences: &[(u8, u64)]) -> TestResult<(Folder, Connection)> {
    let folder = Folder::new()?;
    let database = Connection::open(folder.database())?;
    configure_and_migrate(&database, 4_096)?;
    for &(seed, absent_for_s) in absences {
        let public_key = SigningKey::from_bytes(&[seed; 32]).verifying_key();
        let key_id = KeyId::derive(SignatureAlgorithm::Ed25519, public_key.as_bytes());
        let last_seen_s = i64::try_from(unix_timestamp_secs() - absent_for_s)?;
        database.execute(
            "INSERT INTO players VALUES (?1, ?2, 1, ?3, 1, ?4)",
            params![
                key_id.as_bytes().as_slice(),
                public_key.as_bytes().as_slice(),
                format!("P{seed}"),
                last_seen_s
            ],
        )?;
        database.execute(
            "INSERT INTO league_ratings
             (league, key_id, rating, wins, losses, draws, updated_at_s, public_id)
             VALUES (1, ?1, 1016, 1, 0, 0, 1, randomblob(16))",
            [key_id.as_bytes().as_slice()],
        )?;
    }
    Ok((folder, database))
}

async fn serve(folder: &Folder) -> TestResult<ServerInstance> {
    let config = ServerConfig {
        storage: StorageLocation::File(folder.database()),
        retention_days: 30,
        db_recovery_ms: 50,
        db_max_page_count: 4_096,
        ..test_config()
    };
    Ok(ServerInstance::start(config, rules()?).await?)
}

fn ranked(server: &ServerInstance) -> Vec<String> {
    let board = &server.storage().snapshots().vanilla;
    let mut names: Vec<_> = board.entries.iter().map(|e| e.nickname.clone()).collect();
    names.sort();
    names
}

async fn wait_for_ranked(server: &ServerInstance, expected: &[&str]) -> TestResult {
    let reached = common::wait_until(|| ranked(server) == expected).await;
    reached.map_err(|err| format!("{err}: {:?}", ranked(server)).into())
}

async fn wait_for_metric(server: &ServerInstance, name: &str) -> TestResult {
    timeout(2 * PATIENCE, async {
        while metric(server.admin_addr(), name).await? == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok(())
    })
    .await?
}

async fn wait_for_the_first_pass(folder: &Folder) -> TestResult {
    let journal = folder.path().join("state.sqlite3-wal");
    common::wait_until(|| std::fs::metadata(&journal).is_ok_and(|file| file.len() == 0)).await
}

#[tokio::test]
async fn days_without_service_do_not_count() -> TestResult {
    let (folder, _database) = database_with(&[(1, 400 * DAY), (2, 31 * DAY)])?;
    folder.record_days(29, unix_timestamp_secs())?;
    let server = serve(&folder).await?;
    wait_for_the_first_pass(&folder).await?;
    server.storage().flush().await?;
    assert_eq!(ranked(&server), ["P1", "P2"]);
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn the_server_erases_after_the_days_of_its_setting() -> TestResult {
    let (folder, _database) = database_with(&[(1, 31 * DAY), (2, 29 * DAY)])?;
    folder.record_days(30, unix_timestamp_secs())?;
    let server = serve(&folder).await?;
    wait_for_ranked(&server, &["P2"]).await?;
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_login_starts_the_days_again() -> TestResult {
    let absent_for = 29 * DAY + 12 * HOUR;
    let (folder, database) = database_with(&[(1, absent_for), (2, absent_for)])?;
    folder.record_days(30, unix_timestamp_secs())?;
    let server = serve(&folder).await?;
    drop(Client::connect(server.local_addr(), 1).await?);
    server.storage().flush().await?;
    assert_eq!(ranked(&server), ["P1", "P2"]);
    server.shutdown().await?;
    database.execute_batch(
        "UPDATE players SET last_seen_s = last_seen_s - 86400;
         UPDATE recorded_days SET seen_at_s = seen_at_s - 86400;",
    )?;
    let server = serve(&folder).await?;
    wait_for_ranked(&server, &["P1"]).await?;
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_running_server_erases_again_each_day() -> TestResult {
    let (folder, database) = database_with(&[(1, 30 * DAY + 12 * HOUR), (2, 0)])?;
    folder.record_days(30, unix_timestamp_secs() - DAY + 1)?;
    let server = serve(&folder).await?;
    wait_for_ranked(&server, &["P2"]).await?;
    server.shutdown().await?;
    let days: u32 =
        database.query_row("SELECT COUNT(*) FROM recorded_days", [], |row| row.get(0))?;
    assert_eq!(days, 32);
    Ok(())
}

#[tokio::test]
async fn an_erasure_refused_by_a_locked_database_is_soon_tried_again() -> TestResult {
    let (folder, _database) = database_with(&[(1, 30 * DAY + 12 * HOUR), (2, 0)])?;
    folder.record_days(30, unix_timestamp_secs() - DAY + 3)?;
    let server = serve(&folder).await?;
    wait_for_the_first_pass(&folder).await?;
    let external = folder.lock_database()?;
    wait_for_metric(&server, POSTPONED_BY_STORAGE).await?;
    assert_eq!(ranked(&server), ["P1", "P2"]);
    external.execute_batch("COMMIT")?;
    wait_for_ranked(&server, &["P2"]).await?;
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_wrong_clock_erases_nobody_and_is_reported() -> TestResult {
    let now = unix_timestamp_secs();
    for newest_day in [
        now - 366 * DAY,
        now - 3 * DAY,
        now + 3 * DAY,
        now + 366 * DAY,
    ] {
        let (folder, database) = database_with(&[(1, 366 * DAY), (2, 400 * DAY)])?;
        folder.record_days(30, newest_day)?;
        let server = serve(&folder).await?;
        wait_for_metric(&server, POSTPONED_BY_CLOCK).await?;
        drop(Client::connect(server.local_addr(), 3).await?);
        server.storage().flush().await?;
        assert_eq!(ranked(&server), ["P1", "P2"]);
        server.shutdown().await?;
        let login: i64 = database.query_row(
            "SELECT last_seen_s FROM players WHERE nickname = 'P3'",
            [],
            |row| row.get(0),
        )?;
        let credible = newest_day..=newest_day + 2 * DAY;
        assert!(credible.contains(&u64::try_from(login)?), "{login}");
    }
    Ok(())
}

#[tokio::test]
async fn a_login_refused_after_a_retry_gives_no_rating() -> TestResult {
    let (folder, external) = database_with(&[(1, HOUR)])?;
    let server = serve(&folder).await?;
    external.execute_batch(
        "BEGIN IMMEDIATE;
         CREATE TABLE padding (bytes BLOB);
         CREATE TRIGGER fill AFTER INSERT ON players WHEN NEW.nickname = 'P2'
         BEGIN INSERT INTO padding VALUES (zeroblob(32 * 1024 * 1024)); END;",
    )?;
    let login = |seed: u8| {
        let public_key = SigningKey::from_bytes(&[seed; 32]).verifying_key();
        let alg = SignatureAlgorithm::Ed25519;
        PlayerUpsert {
            key_id: KeyId::derive(alg, public_key.as_bytes()),
            public_key: public_key.to_bytes(),
            alg,
            nickname: format!("P{seed}"),
            seen_at_s: unix_timestamp_secs(),
        }
    };
    let store = server.storage();
    let first = store.try_upsert_player(login(3))?;
    common::wait_until(|| store.error_count() > 0).await?;
    let refused = store.try_upsert_player(login(1))?;
    let accepted = store.try_upsert_player(login(2))?;
    external.execute_batch("COMMIT")?;
    assert_eq!(first.await?, [None, None]);
    let failures = store.error_count();
    common::wait_until(|| store.error_count() > failures).await?;
    external.execute_batch(
        "BEGIN IMMEDIATE;
         DROP TRIGGER fill;
         CREATE TRIGGER refuse BEFORE UPDATE ON players
         BEGIN SELECT RAISE(ABORT, 'refused'); END;
         COMMIT;",
    )?;
    assert_eq!(accepted.await?, [None, None]);
    assert!(refused.await.is_err());
    server.shutdown().await?;
    Ok(())
}
