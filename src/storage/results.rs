use playdqmj1_core::proto::KeyId;
use rusqlite::{OptionalExtension, Savepoint, params};

use crate::error::ServerError;
use crate::pvp::{INITIAL_RATING, RatingOutcome, compute_elo_update};
use crate::storage::MatchRecord;

pub(super) fn record_match(
    sp: &Savepoint<'_>,
    m: &MatchRecord,
) -> Result<RatingOutcome, ServerError> {
    let rating = |key: KeyId| -> Result<i32, ServerError> {
        let mut stmt = sp.prepare_cached(
            "SELECT rating FROM league_ratings WHERE league = ?1 AND key_id = ?2",
        )?;
        Ok(stmt
            .query_row(
                params![m.league.as_u8(), key.as_bytes().as_slice()],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(INITIAL_RATING))
    };
    let elo = compute_elo_update(rating(m.p0_key_id)?, rating(m.p1_key_id)?, m.winner_side);
    let ts = i64::try_from(m.finished_at_s).unwrap_or(i64::MAX);
    let league = i64::from(m.league.as_u8());
    let match_id = i64::try_from(m.match_id).unwrap_or(i64::MAX);
    sp.execute(
        "INSERT INTO matches
         (match_id, league, p0_key_id, p1_key_id, winner_side, end_reason, turns, p0_delta, p1_delta, finished_at_s)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            match_id,
            league,
            m.p0_key_id.as_bytes().as_slice(),
            m.p1_key_id.as_bytes().as_slice(),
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
    Ok(elo)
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
            key_id: m.p0_key_id,
            rating: elo.p0_new,
            win: w0,
            loss: l0,
            draw: d0,
            ts,
        },
        RatingUpdate {
            league,
            key_id: m.p1_key_id,
            rating: elo.p1_new,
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
    win: i64,
    loss: i64,
    draw: i64,
    ts: i64,
}

fn upsert_rating(sp: &Savepoint<'_>, u: &RatingUpdate) -> Result<(), ServerError> {
    sp.execute(
        "INSERT INTO league_ratings (league, key_id, rating, wins, losses, draws, updated_at_s)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(league, key_id) DO UPDATE SET
             rating = excluded.rating,
             wins = league_ratings.wins + excluded.wins,
             losses = league_ratings.losses + excluded.losses,
             draws = league_ratings.draws + excluded.draws,
             updated_at_s = excluded.updated_at_s",
        params![
            u.league,
            u.key_id.as_bytes().as_slice(),
            u.rating,
            u.win,
            u.loss,
            u.draw,
            u.ts
        ],
    )?;
    Ok(())
}
