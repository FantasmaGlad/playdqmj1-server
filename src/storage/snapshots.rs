use playdqmj1_core::proto::{KEY_ID_LEN, KeyId, League};
use rusqlite::{Connection, params};

use crate::error::ServerError;
use crate::storage::{LeaderboardEntry, LeaderboardSnapshots, LeagueLeaderboard};

const MAX_SNAPSHOT_ENTRIES: i64 = 500;

struct Totals {
    players: u64,
    matches: u64,
}

pub(super) struct LeagueTotals {
    vanilla: Totals,
    untested: Totals,
}

impl LeagueTotals {
    pub(super) fn load(conn: &Connection) -> Result<Self, ServerError> {
        let mut stmt = conn.prepare(
            "SELECT COUNT(*), COALESCE(SUM(wins),0) + COALESCE(SUM(draws),0)/2
             FROM league_ratings WHERE league=?1",
        )?;
        let mut load = |league: League| {
            stmt.query_row([league.as_u8()], |row| {
                let count = |column| {
                    let value: i64 = row.get(column)?;
                    u64::try_from(value)
                        .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(column, value))
                };
                Ok(Totals {
                    players: count(0)?,
                    matches: count(1)?,
                })
            })
        };
        Ok(Self {
            vanilla: load(League::Vanilla)?,
            untested: load(League::Untested)?,
        })
    }

    pub(super) fn record(&mut self, league: League, new_players: u64) {
        let totals = match league {
            League::Vanilla => &mut self.vanilla,
            League::Untested => &mut self.untested,
        };
        totals.players += new_players;
        totals.matches += 1;
    }
}

pub(super) fn load_snapshots(
    conn: &Connection,
    generation: u64,
    totals: &LeagueTotals,
) -> Result<LeaderboardSnapshots, ServerError> {
    Ok(LeaderboardSnapshots {
        generation,
        updated_at_s: crate::auth::unix_timestamp_secs(),
        vanilla: load_league_board(conn, League::Vanilla, &totals.vanilla)?,
        untested: load_league_board(conn, League::Untested, &totals.untested)?,
    })
}

fn load_league_board(
    conn: &Connection,
    league: League,
    totals: &Totals,
) -> Result<LeagueLeaderboard, ServerError> {
    let mut stmt = conn.prepare_cached(
        "SELECT r.key_id, p.nickname, r.rating, r.wins, r.losses, r.draws,
            r.public_id, r.species_1, r.species_2, r.species_3
         FROM league_ratings r
         JOIN players p ON p.key_id = r.key_id
         WHERE r.league = ?1
         ORDER BY r.rating DESC, r.wins DESC, r.key_id ASC
         LIMIT ?2",
    )?;
    let entries = stmt
        .query_map(params![league.as_u8(), MAX_SNAPSHOT_ENTRIES], |row| {
            let species: [Option<u16>; 3] = [row.get(7)?, row.get(8)?, row.get(9)?];
            Ok(LeaderboardEntry {
                key_id: KeyId(row.get::<_, [u8; KEY_ID_LEN]>(0)?),
                nickname: row.get(1)?,
                rating: row.get(2)?,
                wins: row.get(3)?,
                losses: row.get(4)?,
                draws: row.get(5)?,
                public_id: row.get(6)?,
                winning_species: species.into_iter().flatten().collect(),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(LeagueLeaderboard {
        entries,
        ranked_players: totals.players,
        ranked_matches: totals.matches,
    })
}
