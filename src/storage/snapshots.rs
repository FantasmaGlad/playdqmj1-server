use playdqmj1_core::proto::{KEY_ID_LEN, KeyId, League};
use rusqlite::{Connection, params};

use crate::error::ServerError;
use crate::storage::prune::Standing;
use crate::storage::{LeaderboardEntry, LeaderboardSnapshots, LeagueLeaderboard};

const MAX_SNAPSHOT_ENTRIES: i64 = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Totals {
    players: u64,
    wins: u64,
    draws: u64,
}

impl Totals {
    const fn matches(&self) -> u64 {
        self.wins + self.draws / 2
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct LeagueTotals {
    vanilla: Totals,
    untested: Totals,
}

impl LeagueTotals {
    pub(super) fn load(conn: &Connection) -> Result<Self, ServerError> {
        let mut stmt = conn.prepare(
            "SELECT COUNT(*), COALESCE(SUM(wins),0), COALESCE(SUM(draws),0)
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
                    wins: count(1)?,
                    draws: count(2)?,
                })
            })
        };
        Ok(Self {
            vanilla: load(League::Vanilla)?,
            untested: load(League::Untested)?,
        })
    }

    fn of(&mut self, league: League) -> &mut Totals {
        match league {
            League::Vanilla => &mut self.vanilla,
            League::Untested => &mut self.untested,
        }
    }

    pub(super) fn record(&mut self, league: League, new_players: u64, drawn: bool) {
        let totals = self.of(league);
        totals.players += new_players;
        if drawn {
            totals.draws += 2;
        } else {
            totals.wins += 1;
        }
    }

    pub(super) fn forget(&mut self, standing: &Standing) {
        let Ok(league) = League::from_raw(standing.league) else {
            return;
        };
        let totals = self.of(league);
        totals.players = totals.players.saturating_sub(1);
        totals.wins = totals.wins.saturating_sub(standing.wins.into());
        totals.draws = totals.draws.saturating_sub(standing.draws.into());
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
        ranked_matches: totals.matches(),
    })
}
