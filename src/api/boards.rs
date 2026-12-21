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
use tokio::task::JoinHandle;

use super::response::{Document, PRIVATE, Problem, Result, SHARED, hex128, utc};
use crate::storage::{LeaderboardEntry, LeaderboardSnapshots, LeagueLeaderboard, StorageHandle};

const PAGE_SIZE: usize = 50;
const RETRY: Duration = Duration::from_secs(1);
const RETENTION: Duration = Duration::from_secs(60);
const MAX_EDITIONS: usize = 32;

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
    generation: u64,
    vanilla: Vec<Page>,
    untested: Vec<Page>,
    stats: Published,
}

impl Edition {
    fn build(source: &LeaderboardSnapshots) -> Result<Self> {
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
            generation: source.generation,
            stats,
            vanilla: pages("vanilla", &source.vanilla, &stamp)?,
            untested: pages("untested", &source.untested, &stamp)?,
        })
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
        {
            self.previous.push_front((now, old));
            self.previous.truncate(MAX_EDITIONS - 1);
            self.previous
                .retain(|(t, _)| now.duration_since(*t) < RETENTION);
        }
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
pub(super) struct Boards(Arc<ArcSwap<History>>, Arc<AtomicBool>);

impl Boards {
    pub fn new(storage: &StorageHandle) -> Result<Self> {
        let current = Arc::new(Edition::build(&storage.snapshots())?);
        Ok(Self(
            Arc::new(ArcSwap::from_pointee(History {
                current,
                previous: VecDeque::new(),
            })),
            Arc::default(),
        ))
    }

    fn refresh(&self, storage: &StorageHandle) -> Result<()> {
        let source = storage.snapshots();

        let mut history = self.0.load().as_ref().clone();
        if source.generation != history.current.generation {
            history.replace(Edition::build(&source)?, Instant::now());
            self.0.store(Arc::new(history));
        }
        Ok(())
    }

    pub fn run(
        &self,
        storage: StorageHandle,
        mut shutdown: watch::Receiver<bool>,
    ) -> JoinHandle<()> {
        let boards = self.clone();
        let mut generations = storage.subscribe();
        generations.mark_changed();
        tokio::spawn(async move {
            loop {
                let retry = boards.failed();
                tokio::select! {
                    _ = shutdown.changed() => break,
                    changed = generations.changed() => {
                        if changed.is_err() {
                            break;
                        }
                    }
                    () = tokio::time::sleep(RETRY), if retry => {}
                }
                boards.update(&storage).await;
            }
        })
    }

    async fn update(&self, storage: &StorageHandle) {
        let source = storage.clone();
        let target = self.clone();
        let result = tokio::task::spawn_blocking(move || target.refresh(&source)).await;
        let failed = !matches!(result, Ok(Ok(())));
        if failed {
            tracing::error!(?result, "failed to refresh public rankings");
        }
        self.1.store(failed, Ordering::Release);
    }

    pub fn failed(&self) -> bool {
        self.1.load(Ordering::Acquire)
    }

    pub fn respond(
        &self,
        query: Option<Query<'_>>,
        headers: &HeaderMap,
        storage: &StorageHandle,
    ) -> Result<Response> {
        let history = self.0.load();

        let doc = match query {
            Some(q) => history.lookup(q, Instant::now())?,
            None => &history.current.stats,
        };
        Ok(doc.respond(headers, storage.is_stale() || self.failed()))
    }
}
