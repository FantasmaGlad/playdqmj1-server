use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ed25519_dalek::{Signer, SigningKey};
use playdqmj1_core::proto::{
    BattleTeamSnapshot, ClientAuth, KeyId, League, MatchEndReason, Nickname, SignatureAlgorithm,
    TeamMonster, build_auth_transcript, solve_pow,
};
use playdqmj1_server::auth::AuthChallenge;
use playdqmj1_server::net::limits::ConnectionLimiter;
use playdqmj1_server::pvp::INITIAL_RATING;
use playdqmj1_server::storage::writer::WriterTiming;
use playdqmj1_server::storage::{MatchRecord, PlayerUpsert, StorageHandle};
use playdqmj1_server::{LoadedRules, ServerConfig, StorageLocation};

fn temp_dir_path(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!(
        "playdqmj1-srv-{tag}-{}-{nanos}",
        std::process::id()
    ));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn monster(hp: u16, atk: u16, def: u16, agi: u16) -> TeamMonster {
    TeamMonster {
        species_id: 1,
        level: 20,
        max_hp: hp,
        max_mp: 30,
        attack: atk,
        defense: def,
        agility: agi,
        wisdom: 80,
        resistances: [1; 20],
        evasion_tier: 0,
        crit_denom: 32,
    }
}

fn timing(batch_ms: u64) -> WriterTiming {
    WriterTiming {
        batch: Duration::from_millis(batch_ms),
        recovery: Duration::from_secs(1),
    }
}

fn key_for(seed: u32) -> (KeyId, [u8; 32]) {
    let mut raw = [0u8; 32];
    raw[0..4].copy_from_slice(&seed.to_le_bytes());
    raw[31] = 0x55;
    (KeyId::derive(SignatureAlgorithm::Ed25519, &raw), raw)
}

fn stored_rating(conn: &rusqlite::Connection, key: KeyId) -> Result<i32, rusqlite::Error> {
    conn.query_row(
        "SELECT rating FROM league_ratings WHERE league = ?1 AND key_id = ?2",
        rusqlite::params![League::Vanilla.as_u8(), key.as_bytes().as_slice()],
        |row| row.get(0),
    )
}

#[test]
fn vanilla_species_validation_and_from_dir_require_enmy_kind_table()
-> Result<(), Box<dyn std::error::Error>> {
    let dmg = vec![0u8; 256 * 8];
    let tok = vec![0u8; 256 * 40];
    let no_species = LoadedRules::from_raw(dmg.clone(), tok.clone(), None, None, None)?;
    let valid = BattleTeamSnapshot::new(&[monster(200, 100, 100, 100)])?;
    assert!(no_species.validate_team(League::Vanilla, &valid).is_err());
    no_species.validate_team(League::Untested, &valid)?;

    let synth = LoadedRules::synthetic()?;
    synth.validate_team(League::Vanilla, &valid)?;
    let overcap = BattleTeamSnapshot::new(&[monster(999, 400, 400, 400)])?;
    assert!(synth.validate_team(League::Vanilla, &overcap).is_err());
    synth.validate_team(League::Untested, &overcap)?;

    let dir = temp_dir_path("from-dir");
    std::fs::write(dir.join("DamageTbl.bin"), &dmg)?;
    std::fs::write(dir.join("TokugiDataTbl.bin"), &tok)?;
    assert!(LoadedRules::from_dir(&dir).is_err());
    let mut ekt = vec![0u8; 8 + 2 * 136];
    ekt[0..4].copy_from_slice(b"EKT\0");
    ekt[4..8].copy_from_slice(&2u32.to_le_bytes());
    let base = 8 + 136;
    for slot in 0..6 {
        let off = base + 0x1C + slot * 2;
        ekt[off..off + 2].copy_from_slice(&500u16.to_le_bytes());
    }
    std::fs::write(dir.join("EnmyKindTbl.bin"), &ekt)?;
    let loaded = LoadedRules::from_dir(&dir)?;
    loaded.validate_team(League::Vanilla, &valid)?;
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn elo_tracks_players_beyond_top_500_and_consecutive_matches_without_flush()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = temp_dir_path("top500");
    let db = StorageLocation::File(dir.join("board.sqlite3"));
    let storage = StorageHandle::spawn(&db, 4_096, timing(10), 4_096)?;

    for i in 1u32..=510 {
        let (key_id, pubkey) = key_for(i);
        storage.try_upsert_player(PlayerUpsert {
            key_id,
            public_key: pubkey,
            alg: SignatureAlgorithm::Ed25519,
            nickname: format!("P{i}"),
            seen_at_s: 1_750_000_000,
        })?;
    }
    for (mid, i) in (1u64..).zip(1u32..=505) {
        let (k0, _) = key_for(i);
        let (k1, _) = key_for(510);
        let receipt = storage.try_record_match(MatchRecord {
            match_id: mid,
            league: League::Vanilla,
            p0_key_id: k0,
            p1_key_id: k1,
            winner_side: 0,
            end_reason: MatchEndReason::Knockout,
            turns: 2,
            winning_species: [Some(1), None, None],
            finished_at_s: 1_750_000_000 + mid,
        })?;
        drop(receipt);
    }
    storage.flush().await?;
    let snaps = storage.snapshots();
    assert_eq!(snaps.vanilla.entries.len(), 500);
    assert_eq!(snaps.vanilla.ranked_players, 506);
    assert_eq!(snaps.vanilla.ranked_matches, 505);

    let (k510, _) = key_for(510);
    let stored = rusqlite::Connection::open(dir.join("board.sqlite3"))?;
    let rating_510 = stored_rating(&stored, k510)?;
    assert!(rating_510 < INITIAL_RATING);
    let (k1, _) = key_for(1);
    let record = |match_id| {
        storage.try_record_match(MatchRecord {
            match_id,
            league: League::Vanilla,
            p0_key_id: k510,
            p1_key_id: k1,
            winner_side: 0,
            end_reason: MatchEndReason::Knockout,
            turns: 2,
            winning_species: [Some(1), None, None],
            finished_at_s: 1_750_000_000 + match_id,
        })
    };
    let a = record(506)?;
    let duplicate = record(506)?;
    let b = record(507)?;
    let elo_a = a.await?;
    assert!(duplicate.await.is_err());
    let elo_b = b.await?;
    assert_eq!(elo_b.p0_new, elo_a.p0_new + i32::from(elo_b.p0_delta));
    assert_eq!(stored_rating(&stored, k510)?, elo_b.p0_new);
    assert!(elo_a.p0_new > rating_510);
    assert!(elo_b.p0_new > elo_a.p0_new);

    storage.shutdown().await?;
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn restart_persists_next_match_id_and_savepoint_isolates_bad_commands()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = temp_dir_path("restart");
    let db = StorageLocation::File(dir.join("state.sqlite3"));
    let (k0, pk0) = key_for(1);
    let (k1, pk1) = key_for(2);
    let (k_bad, _) = key_for(999);
    let (k_good, pk_good) = key_for(3);

    {
        let storage = StorageHandle::spawn(&db, 4_096, timing(10), 256)?;
        assert_eq!(storage.initial_next_match_id(), 1);
        for (key_id, public_key, nick) in [(k0, pk0, "A"), (k1, pk1, "B")] {
            storage.try_upsert_player(PlayerUpsert {
                key_id,
                public_key,
                alg: SignatureAlgorithm::Ed25519,
                nickname: nick.to_string(),
                seen_at_s: 100,
            })?;
        }
        let accepted = storage.try_record_match(MatchRecord {
            match_id: 1,
            league: League::Vanilla,
            p0_key_id: k0,
            p1_key_id: k1,
            winner_side: 0,
            end_reason: MatchEndReason::Knockout,
            turns: 1,
            winning_species: [Some(1), None, None],
            finished_at_s: 101,
        })?;
        let receipt = storage.try_record_match(MatchRecord {
            match_id: 2,
            league: League::Vanilla,
            p0_key_id: k_bad,
            p1_key_id: k1,
            winner_side: 0,
            end_reason: MatchEndReason::Knockout,
            turns: 1,
            winning_species: [Some(1), None, None],
            finished_at_s: 102,
        })?;
        storage.try_upsert_player(PlayerUpsert {
            key_id: k_good,
            public_key: pk_good,
            alg: SignatureAlgorithm::Ed25519,
            nickname: "Survivor".to_string(),
            seen_at_s: 103,
        })?;
        storage.flush().await?;
        assert_eq!(accepted.await?.p0_delta, 16);
        assert!(receipt.await.is_err());
        storage.shutdown().await?;
    }

    let reopened = StorageHandle::spawn(&db, 4_096, timing(10), 256)?;
    assert_eq!(reopened.initial_next_match_id(), 2);
    reopened.shutdown().await?;

    let conn = rusqlite::Connection::open(dir.join("state.sqlite3"))?;
    assert!(stored_rating(&conn, k0)? > INITIAL_RATING);
    let survivors: i64 = conn.query_row(
        "SELECT COUNT(*) FROM players WHERE nickname = 'Survivor'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(survivors, 1);
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn active_page_pruning_bounds_file_database_growth() -> Result<(), Box<dyn std::error::Error>>
{
    let dir = temp_dir_path("prune");
    let path = dir.join("bounded.sqlite3");
    let storage = StorageHandle::spawn(&StorageLocation::File(path.clone()), 64, timing(5), 4_096)?;
    storage.protect_connected(ConnectionLimiter::new(1, 1, 1));
    for i in 1u32..=1_200 {
        let (key_id, public_key) = key_for(i);
        storage.try_upsert_player(PlayerUpsert {
            key_id,
            public_key,
            alg: SignatureAlgorithm::Ed25519,
            nickname: format!("Ghost{i:04}"),
            seen_at_s: u64::from(i),
        })?;
        if i % 100 == 0 {
            storage.flush().await?;
        }
    }
    let (first_id, first_pub) = key_for(9_001);
    let (second_id, second_pub) = key_for(9_002);
    let now_s = playdqmj1_server::auth::unix_timestamp_secs();
    storage.try_upsert_player(PlayerUpsert {
        key_id: first_id,
        public_key: first_pub,
        alg: SignatureAlgorithm::Ed25519,
        nickname: "FreshA".to_string(),
        seen_at_s: now_s,
    })?;
    storage.try_upsert_player(PlayerUpsert {
        key_id: second_id,
        public_key: second_pub,
        alg: SignatureAlgorithm::Ed25519,
        nickname: "FreshB".to_string(),
        seen_at_s: now_s,
    })?;
    storage.flush().await?;
    let receipt = storage.try_record_match(MatchRecord {
        match_id: 1,
        league: League::Vanilla,
        p0_key_id: first_id,
        p1_key_id: second_id,
        winner_side: 0,
        end_reason: MatchEndReason::Knockout,
        turns: 1,
        winning_species: [Some(1), None, None],
        finished_at_s: now_s,
    })?;
    storage.flush().await?;
    assert_eq!(receipt.await?.p0_delta, 16);
    assert_eq!(storage.snapshots().vanilla.entries.len(), 2);
    storage.shutdown().await?;

    let conn = rusqlite::Connection::open(&path)?;
    let remaining: i64 = conn.query_row("SELECT COUNT(*) FROM players", [], |r| r.get(0))?;
    let page_count: u32 = conn.pragma_query_value(None, "page_count", |r| r.get(0))?;
    let freelist_count: u32 = conn.pragma_query_value(None, "freelist_count", |r| r.get(0))?;
    assert!(remaining < 1_202);
    assert!(page_count.saturating_sub(freelist_count) <= 64);
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[test]
fn config_validation_and_auth_challenge_boundaries() -> Result<(), Box<dyn std::error::Error>> {
    let mut cfg = ServerConfig {
        turn_timeout_secs: 0,
        ..ServerConfig::default()
    };
    assert!(cfg.validate().is_err());
    cfg.turn_timeout_secs = 45;
    cfg.auth_timeout_secs = 0;
    assert!(cfg.validate().is_err());
    cfg.auth_timeout_secs = 15;
    cfg.max_rooms = 0;
    assert!(cfg.validate().is_err());

    let challenge = AuthChallenge {
        nonce: [0x33; 32],
        server_time_s: 1_000,
        expires_at_s: 1_015,
        pow_difficulty: 8,
    };
    let signing_key = SigningKey::from_bytes(&[7u8; 32]);
    let pubkey = signing_key.verifying_key().to_bytes();
    let key_id = KeyId::derive(SignatureAlgorithm::Ed25519, &pubkey);
    let nick = Nickname::from_str_checked("Scout")?;
    let client_nonce = [4u8; 16];
    let Some(pow_nonce) = solve_pow(&challenge.nonce, &client_nonce, 8, 500_000) else {
        return Err("failed to solve pow".into());
    };
    let transcript = build_auth_transcript(
        SignatureAlgorithm::Ed25519,
        key_id,
        &challenge.nonce,
        &client_nonce,
        challenge.expires_at_s,
        &nick,
    );
    let signature = signing_key.sign(transcript.as_bytes()).to_bytes();
    let valid_auth = ClientAuth {
        alg: SignatureAlgorithm::Ed25519,
        key_id,
        public_key: pubkey,
        client_nonce,
        pow_nonce,
        nickname: nick,
        signature,
    };
    challenge.verify_response(1_010, &valid_auth)?;
    assert!(challenge.verify_response(1_016, &valid_auth).is_err());
    let mut bad_pow = valid_auth;
    bad_pow.pow_nonce = bad_pow.pow_nonce.wrapping_add(1);
    assert!(challenge.verify_response(1_010, &bad_pow).is_err());
    Ok(())
}

#[tokio::test]
async fn public_standings_survive_pruning_and_replace_only_the_winners_party()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = temp_dir_path("public");
    let path = dir.join("board.sqlite3");
    let location = StorageLocation::File(path.clone());
    let open = || StorageHandle::spawn(&location, 4096, timing(5), 64);
    let store = open()?;
    for i in [1, 2] {
        let (key_id, public_key) = key_for(i);
        store.try_upsert_player(PlayerUpsert {
            key_id,
            public_key,
            alg: SignatureAlgorithm::Ed25519,
            nickname: "Same".into(),
            seen_at_s: 100,
        })?;
    }
    let first = key_for(1).0;
    let second = key_for(2).0;
    let record = |id, league, winner_side, winning_species| {
        store.try_record_match(MatchRecord {
            match_id: id,
            league,
            p0_key_id: first,
            p1_key_id: second,
            winner_side,
            winning_species,
            end_reason: MatchEndReason::Knockout,
            turns: 1,
            finished_at_s: id,
        })
    };
    let full = [Some(2), Some(9), Some(9)];
    record(1, League::Vanilla, 0, full)?.await?;
    store.flush().await?;
    let initial = store.snapshots();
    let public_id = initial.vanilla.entries[0].public_id;
    assert_eq!(initial.vanilla.entries[0].winning_species, [2, 9, 9]);
    record(2, League::Vanilla, 0, [Some(8), None, None])?.await?;
    record(3, League::Vanilla, 1, full)?.await?;
    record(4, League::Vanilla, 2, [None; 3])?.await?;
    record(5, League::Untested, 0, [Some(0), Some(65535), None])?.await?;
    store.flush().await?;
    let current = store.snapshots();
    let v = &current.vanilla;
    assert_eq!((v.ranked_players, v.ranked_matches), (2, 4));
    assert_eq!(v.entries[0].public_id, public_id);
    assert_eq!(v.entries[0].winning_species, [8]);
    assert_eq!(v.entries[1].winning_species, [2, 9, 9]);
    assert_eq!(v.entries[0].draws, 1);
    assert_eq!(current.untested.ranked_matches, 1);
    assert_ne!(current.untested.entries[0].public_id, public_id);
    assert_eq!(current.untested.entries[0].winning_species, [0, 65535]);
    store.shutdown().await?;
    let db = rusqlite::Connection::open(path)?;
    db.execute("DELETE FROM matches", [])?;
    drop(db);
    let reopened = open()?;
    assert_eq!(reopened.snapshots().vanilla, current.vanilla);
    assert_eq!(reopened.snapshots().untested, current.untested);
    reopened.shutdown().await?;
    std::fs::remove_dir_all(dir)?;
    Ok(())
}
