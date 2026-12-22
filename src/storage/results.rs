use playdqmj1_core::proto::KeyId;
use rusqlite::types::Type;
use rusqlite::{Connection, OptionalExtension, Savepoint, params};

use crate::error::ServerError;
use crate::pvp::{INITIAL_RATING, RatingOutcome, compute_elo_update};
use crate::storage::MatchRecord;
use crate::storage::players::register_missing;

pub(super) fn sql_integer(value: u64) -> Result<i64, ServerError> {
    i64::try_from(value)
        .map_err(|err| ServerError::Db(rusqlite::Error::ToSqlConversionFailure(Box::new(err))))
}

pub(super) fn next_match_id(conn: &Connection) -> Result<u64, ServerError> {
    let max_id: i64 =
        conn.query_row("SELECT COALESCE(MAX(match_id), 0) FROM matches", [], |r| {
            r.get(0)
        })?;
    let max_id = u64::try_from(max_id).map_err(|err| {
        ServerError::Db(rusqlite::Error::FromSqlConversionFailure(
            0,
            Type::Integer,
            Box::new(err),
        ))
    })?;
    Ok(max_id.saturating_add(1))
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct RecordedMatch {
    pub(super) elo: RatingOutcome,
    pub(super) new_players: u64,
}

pub(super) fn record_match(
    sp: &Savepoint<'_>,
    m: &MatchRecord,
) -> Result<RecordedMatch, ServerError> {
    let rating = |key: KeyId| -> Result<Option<i32>, ServerError> {
        let mut stmt = sp.prepare_cached(
            "SELECT rating FROM league_ratings WHERE league = ?1 AND key_id = ?2",
        )?;
        Ok(stmt
            .query_row(
                params![m.league.as_u8(), key.as_bytes().as_slice()],
                |row| row.get(0),
            )
            .optional()?)
    };
    let [p0_key, p1_key] = m.players.each_ref().map(|player| player.key_id);
    for player in &m.players {
        register_missing(sp, player)?;
    }
    let ratings = [rating(p0_key)?, rating(p1_key)?];
    let new_players = ratings.iter().filter(|known| known.is_none()).count() as u64;
    let [p0, p1] = ratings.map(|known| known.unwrap_or(INITIAL_RATING));
    let elo = compute_elo_update(p0, p1, m.winner_side);
    let ts = sql_integer(m.finished_at_s)?;
    let league = i64::from(m.league.as_u8());
    let match_id = sql_integer(m.match_id)?;
    sp.execute(
        "INSERT INTO matches
         (match_id, league, p0_key_id, p1_key_id, winner_side, end_reason, turns, p0_delta, p1_delta, finished_at_s)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            match_id,
            league,
            p0_key.as_bytes().as_slice(),
            p1_key.as_bytes().as_slice(),
            i64::from(m.winner_side),
            i64::from(m.end_reason.as_u8()),
            i64::from(m.turns),
            i64::from(elo.p0_delta),
            i64::from(elo.p1_delta),
            ts
        ],
    )?;
    let (d0, d1) = build_rating_updates(m, league, ts, elo);
    upsert_rating(sp, &d0)?;
    upsert_rating(sp, &d1)?;
    Ok(RecordedMatch { elo, new_players })
}

fn build_rating_updates(
    m: &MatchRecord,
    league: i64,
    ts: i64,
    elo: RatingOutcome,
) -> (RatingUpdate, RatingUpdate) {
    let (w0, l0, d0, w1, l1, d1) = match m.winner_side {
        0 => (1, 0, 0, 0, 1, 0),
        1 => (0, 1, 0, 1, 0, 0),
        _ => (0, 0, 1, 0, 0, 1),
    };
    (
        RatingUpdate {
            league,
            key_id: m.players[0].key_id,
            rating: elo.p0_new,
            species: if w0 == 1 {
                m.winning_species
            } else {
                [None; 3]
            },
            win: w0,
            loss: l0,
            draw: d0,
            ts,
        },
        RatingUpdate {
            league,
            key_id: m.players[1].key_id,
            rating: elo.p1_new,
            species: if w1 == 1 {
                m.winning_species
            } else {
                [None; 3]
            },
            win: w1,
            loss: l1,
            draw: d1,
            ts,
        },
    )
}

struct RatingUpdate {
    league: i64,
    key_id: KeyId,
    rating: i32,
    species: [Option<u16>; 3],
    win: i64,
    loss: i64,
    draw: i64,
    ts: i64,
}

fn upsert_rating(sp: &Savepoint<'_>, u: &RatingUpdate) -> Result<(), ServerError> {
    sp.execute(
        "INSERT INTO league_ratings (league, key_id, rating, wins, losses, draws, updated_at_s, public_id, species_1, species_2, species_3)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, randomblob(16), ?8, ?9, ?10)
         ON CONFLICT(league, key_id) DO UPDATE SET
             rating = excluded.rating,
             wins = league_ratings.wins + excluded.wins,
             losses = league_ratings.losses + excluded.losses,
             draws = league_ratings.draws + excluded.draws,
             species_1 = CASE WHEN excluded.wins=1 THEN excluded.species_1 ELSE league_ratings.species_1 END,
             species_2 = CASE WHEN excluded.wins=1 THEN excluded.species_2 ELSE league_ratings.species_2 END,
             species_3 = CASE WHEN excluded.wins=1 THEN excluded.species_3 ELSE league_ratings.species_3 END,
             updated_at_s = excluded.updated_at_s",
        params![
            u.league,
            u.key_id.as_bytes().as_slice(),
            u.rating,
            u.win,
            u.loss,
            u.draw,
            u.ts, u.species[0], u.species[1], u.species[2]
        ],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use playdqmj1_core::proto::{League, MatchEndReason, SignatureAlgorithm};

    use super::*;
    use crate::storage::PlayerUpsert;
    use crate::storage::schema::configure_and_migrate;

    fn database() -> Result<Connection, ServerError> {
        let conn = Connection::open_in_memory()?;
        configure_and_migrate(&conn, 4096)?;
        Ok(conn)
    }

    fn record(match_id: u64, finished_at_s: u64) -> MatchRecord {
        MatchRecord {
            match_id,
            league: League::Vanilla,
            players: [1, 2].map(|seed| PlayerUpsert {
                key_id: KeyId([seed; 16]),
                public_key: [seed; 32],
                alg: SignatureAlgorithm::Ed25519,
                nickname: format!("P{seed}"),
                seen_at_s: finished_at_s.min(10),
            }),
            winner_side: 0,
            end_reason: MatchEndReason::Knockout,
            turns: 3,
            winning_species: [Some(1), None, None],
            finished_at_s,
        }
    }

    #[test]
    fn out_of_range_identifiers_are_rejected_instead_of_clamped() -> Result<(), ServerError> {
        let mut conn = database()?;
        let mut tx = conn.transaction()?;
        for bad in [record(u64::MAX, 10), record(7, u64::MAX)] {
            let sp = tx.savepoint()?;
            assert!(record_match(&sp, &bad).is_err());
        }
        let sp = tx.savepoint()?;
        record_match(&sp, &record(7, 10))?;
        sp.commit()?;
        tx.commit()?;
        assert_eq!(next_match_id(&conn)?, 8);
        Ok(())
    }

    #[test]
    fn negative_stored_match_identifier_stops_startup() -> Result<(), ServerError> {
        let conn = database()?;
        conn.execute_batch("INSERT INTO matches VALUES (-5, 1, x'01', x'02', 0, 0, 1, 0, 0, 1);")?;
        assert!(next_match_id(&conn).is_err());
        Ok(())
    }
}
