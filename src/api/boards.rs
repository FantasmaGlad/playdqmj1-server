use std::collections::VecDeque;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use axum::http::HeaderMap;
use axum::response::Response;
use playdqmj1_core::proto::League;
use serde::Serialize;
use tokio::sync::watch;

use super::response::{Document, PRIVATE, Problem, Result, SHARED, hex128, utc};
use crate::metrics::Histogram;
use crate::storage::{LeaderboardEntry, LeaderboardSnapshots, LeagueLeaderboard, StorageHandle};

const PAGE_SIZE: usize = 50;
const RETRY: Duration = Duration::from_secs(1);
const RETENTION_SECS: u64 = 60;
const RETENTION: Duration = Duration::from_secs(RETENTION_SECS);
const MAX_PREVIOUS: usize = 30;
const EDITION_INTERVAL: Duration = Duration::from_secs(RETENTION_SECS / MAX_PREVIOUS as u64);

#[derive(Debug, Clone, Copy)]
pub struct Query<'a> {
    league: League,
    cursor: Option<&'a str>,
}

impl<'a> Query<'a> {
    pub fn parse(raw: &'a str) -> Option<Self> {
        let mut league = None;
        let mut cursor = None;
        if raw.len() > 64 {
            return None;
        }
        for pair in raw.split('&') {
            match pair.split_once('=')? {
                ("league", "vanilla") if league.is_none() => league = Some(League::Vanilla),
                ("league", "untested") if league.is_none() => league = Some(League::Untested),
                ("cursor", token)
                    if cursor.is_none()
                        && token.len() == 32
                        && token
                            .bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) =>
                {
                    cursor = Some(token);
                }
                _ => return None,
            }
        }
        Some(Self {
            league: league?,
            cursor,
        })
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Row<'a> {
    rank: usize,
    player_id: String,
    player: &'a str,
    rating: i32,
    wins: u32,
    losses: u32,
    draws: u32,
    winning_team: Option<&'a [u16]>,
}

fn row(index: usize, entry: &LeaderboardEntry) -> Row<'_> {
    Row {
        rank: index + 1,
        player_id: hex128(entry.public_id),
        player: &entry.nickname,
        rating: entry.rating,
        wins: entry.wins,
        losses: entry.losses,
        draws: entry.draws,
        winning_team: (!entry.winning_species.is_empty()).then_some(&entry.winning_species),
    }
}

#[derive(Debug)]
struct Published {
    current: Document,
    stale: Document,
}

impl Published {
    fn respond(&self, headers: &HeaderMap, stale: bool) -> Response {
        if stale {
            self.stale.respond(headers, PRIVATE)
        } else {
            self.current.respond(headers, SHARED)
        }
    }
}

#[derive(Debug)]
struct Page {
    cursor: Option<String>,
    content: Published,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Collection<'a> {
    league: &'static str,
    updated_at: &'a str,
    stale: bool,
    items: Vec<Row<'a>>,
    next_cursor: Option<&'a str>,
}

fn pages(league: &'static str, board: &LeagueLeaderboard, updated_at: &str) -> Result<Vec<Page>> {
    let count = board.entries.len().div_ceil(PAGE_SIZE).max(1);
    let mut result = Vec::with_capacity(count);
    let mut cursor = None;
    for page in 0..count {
        let start = page * PAGE_SIZE;
        let items = board.entries[start..]
            .iter()
            .take(PAGE_SIZE)
            .enumerate()
            .map(|(offset, entry)| row(start + offset, entry))
            .collect();
        let next = if page + 1 < count {
            let mut raw = [0; 16];
            getrandom::fill(&mut raw).map_err(|err| {
                tracing::error!(error = %err, "cursor entropy unavailable");
                Problem::UNAVAILABLE
            })?;
            Some(hex128(raw))
        } else {
            None
        };
        let mut payload = Collection {
            league,
            updated_at,
            stale: false,
            items,
            next_cursor: next.as_deref(),
        };
        let current = Document::json(&payload)?;
        payload.stale = true;
        let content = Published {
            current,
            stale: Document::json(&payload)?,
        };
        result.push(Page { cursor, content });
        cursor = next;
    }
    Ok(result)
}

#[derive(Debug)]
struct Edition {
    source: Arc<LeaderboardSnapshots>,
    vanilla: Vec<Page>,
    untested: Vec<Page>,
    stats: Published,
}

impl Edition {
    fn build(source: Arc<LeaderboardSnapshots>) -> Result<Self> {
        let stamp = utc(source.updated_at_s)?;
        let counts = |board: &LeagueLeaderboard| {
            serde_json::json!({
                "rankedPlayers": board.ranked_players,
                "rankedMatches": board.ranked_matches,
            })
        };
        let summary = |stale: bool| {
            Document::json(&serde_json::json!({
                "updatedAt": stamp,
                "stale": stale,
                "vanilla": counts(&source.vanilla),
                "untested": counts(&source.untested),
            }))
        };
        let stats = Published {
            current: summary(false)?,
            stale: summary(true)?,
        };
        Ok(Self {
            stats,
            vanilla: pages("vanilla", &source.vanilla, &stamp)?,
            untested: pages("untested", &source.untested, &stamp)?,
            source,
        })
    }

    fn shows(&self, source: &LeaderboardSnapshots) -> bool {
        self.source.vanilla == source.vanilla && self.source.untested == source.untested
    }

    fn find(&self, query: Query<'_>) -> Option<&Published> {
        let pages = match query.league {
            League::Vanilla => &self.vanilla,
            League::Untested => &self.untested,
        };
        pages
            .iter()
            .find(|p| p.cursor.as_deref() == query.cursor)
            .map(|p| &p.content)
    }
}

#[derive(Debug, Clone)]
struct History {
    current: Arc<Edition>,
    previous: VecDeque<(Instant, Arc<Edition>)>,
}

impl History {
    fn replace(&mut self, edition: Edition, now: Instant) {
        let old = std::mem::replace(&mut self.current, Arc::new(edition));
        self.previous.push_front((now, old));
        self.previous.truncate(MAX_PREVIOUS);
        self.previous
            .retain(|(t, _)| now.duration_since(*t) < RETENTION);
    }

    fn lookup(&self, query: Query<'_>, now: Instant) -> Result<&Published> {
        self.current
            .find(query)
            .or_else(|| {
                self.previous
                    .iter()
                    .take_while(|(t, _)| now.duration_since(*t) < RETENTION)
                    .find_map(|(_, edition)| edition.find(query))
            })
            .ok_or(Problem::EXPIRED)
    }
}

#[derive(Debug, Clone)]
pub(super) struct Boards {
    history: Arc<ArcSwap<History>>,
    failed: Arc<AtomicBool>,
    builds: Arc<Histogram>,
}

impl Boards {
    pub fn new(storage: &StorageHandle) -> Result<Self> {
        let current = Arc::new(Edition::build(storage.snapshots())?);
        Ok(Self {
            history: Arc::new(ArcSwap::from_pointee(History {
                current,
                previous: VecDeque::new(),
            })),
            failed: Arc::default(),
            builds: Arc::default(),
        })
    }

    fn refresh(&self, storage: &StorageHandle) -> Result<bool> {
        let source = storage.snapshots();
        let mut history = self.history.load().as_ref().clone();
        if history.current.shows(&source) {
            return Ok(false);
        }
        let started = Instant::now();
        history.replace(Edition::build(source)?, Instant::now());
        self.history.store(Arc::new(history));
        self.builds.observe(started.elapsed());
        Ok(true)
    }

    pub async fn run(&self, storage: &StorageHandle, mut shutdown: watch::Receiver<bool>) {
        let mut generations = storage.subscribe();
        generations.mark_changed();
        loop {
            let retry = self.failed();
            tokio::select! {
                _ = shutdown.changed() => break,
                changed = generations.changed() => {
                    if changed.is_err() {
                        break;
                    }
                }
                () = tokio::time::sleep(RETRY), if retry => {}
            }
            if self.update(storage).await {
                tokio::select! {
                    _ = shutdown.changed() => break,
                    () = tokio::time::sleep(EDITION_INTERVAL) => {}
                }
            }
        }
    }

    async fn update(&self, storage: &StorageHandle) -> bool {
        let source = storage.clone();
        let target = self.clone();
        let result = tokio::task::spawn_blocking(move || target.refresh(&source)).await;
        let failed = !matches!(result, Ok(Ok(_)));
        if failed {
            tracing::error!(?result, "failed to refresh public rankings");
        }
        self.failed.store(failed, Ordering::Release);
        matches!(result, Ok(Ok(true)))
    }

    pub fn build_durations(&self) -> &Histogram {
        &self.builds
    }

    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub fn fail(&self) {
        self.failed.store(true, Ordering::Release);
    }

    pub fn respond(
        &self,
        query: Option<Query<'_>>,
        headers: &HeaderMap,
        storage: &StorageHandle,
    ) -> Result<Response> {
        let history = self.history.load();

        let doc = match query {
            Some(q) => history.lookup(q, Instant::now())?,
            None => &history.current.stats,
        };
        Ok(doc.respond(headers, storage.is_stale() || self.failed()))
    }
}

#[cfg(test)]
mod tests {
    use playdqmj1_core::proto::KeyId;

    use super::*;

    fn standings(rating: i32) -> Arc<LeaderboardSnapshots> {
        let entry = |id| LeaderboardEntry {
            key_id: KeyId([id; 16]),
            nickname: "Player".to_owned(),
            public_id: [id; 16],
            winning_species: Vec::new(),
            rating,
            wins: 0,
            losses: 0,
            draws: 0,
        };
        Arc::new(LeaderboardSnapshots {
            vanilla: LeagueLeaderboard {
                entries: (0..=50).map(entry).collect(),
                ranked_players: 51,
                ranked_matches: 0,
            },
            ..LeaderboardSnapshots::default()
        })
    }

    #[test]
    fn unchanged_standings_keep_their_edition() -> Result<()> {
        let (store, _commands) = StorageHandle::unserved(1).map_err(|_| Problem::INTERNAL)?;
        let boards = Boards::new(&store)?;
        let edition = Arc::clone(&boards.history.load().current);
        store.snapshots.store(Arc::new(LeaderboardSnapshots {
            generation: 1,
            updated_at_s: 1,
            ..LeaderboardSnapshots::default()
        }));
        assert!(!boards.refresh(&store)?);
        assert!(Arc::ptr_eq(&edition, &boards.history.load().current));
        store.snapshots.store(standings(7));
        assert!(boards.refresh(&store)?);
        Ok(())
    }

    #[test]
    fn a_cursor_outlives_its_edition_by_the_announced_minute() -> Result<()> {
        let start = Instant::now();
        let mut history = History {
            current: Arc::new(Edition::build(standings(0))?),
            previous: VecDeque::new(),
        };
        let token = history.current.vanilla[1].cursor.clone();
        let query = Query {
            league: League::Vanilla,
            cursor: token.as_deref(),
        };
        let mut now = start;
        for rating in 1..=60 {
            history.replace(Edition::build(standings(rating))?, now);
            let age = now.duration_since(start);
            assert_eq!(
                history.lookup(query, now).is_ok(),
                age < RETENTION,
                "{age:?}"
            );
            now += EDITION_INTERVAL;
        }
        assert_eq!(history.previous.len(), MAX_PREVIOUS);
        Ok(())
    }
}
