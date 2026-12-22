use std::sync::Arc;
use std::time::Duration;

use arc_swap::ArcSwap;
use axum::http::HeaderMap;
use axum::response::Response;
use tokio::sync::watch;
use tokio::time::MissedTickBehavior;

use super::response::{Document, PRIVATE, Result, SHARED, utc};
use crate::auth::unix_timestamp_secs;
use crate::config::VERSION;

const REFRESH: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Activity {
    pub ready: bool,
    pub players: usize,
    pub matches: usize,
}

#[derive(Debug)]
struct Published {
    activity: Activity,
    document: Document,
}

#[derive(Debug)]
pub(super) struct StatusBoard(ArcSwap<Published>);

impl Published {
    fn build(activity: Activity) -> Result<Self> {
        let document = Document::json(&serde_json::json!({
            "status": if activity.ready { "ok" } else { "degraded" },
            "playersOnline": activity.players,
            "activeMatches": activity.matches,
            "version": VERSION,
            "updatedAt": utc(unix_timestamp_secs())?,
        }))?;
        Ok(Self { activity, document })
    }
}

impl StatusBoard {
    pub fn new(activity: Activity) -> Result<Self> {
        Ok(Self(ArcSwap::from_pointee(Published::build(activity)?)))
    }

    fn refresh(&self, activity: Activity) -> Result<()> {
        if self.0.load().activity != activity {
            self.0.store(Arc::new(Published::build(activity)?));
        }
        Ok(())
    }

    pub async fn run(&self, observe: impl Fn() -> Activity, mut shutdown: watch::Receiver<bool>) {
        let mut ticks = tokio::time::interval(REFRESH);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = shutdown.changed() => break,
                _ = ticks.tick() => {
                    if let Err(err) = self.refresh(observe()) {
                        tracing::error!(?err, "failed to refresh the public status");
                    }
                }
            }
        }
    }

    pub fn respond(&self, headers: &HeaderMap) -> Response {
        let published = self.0.load();
        let policy = if published.activity.ready {
            SHARED
        } else {
            PRIVATE
        };
        published.document.respond(headers, policy)
    }
}
