use super::Api;
use crate::config::{REVISION, VERSION};
use crate::metrics::Exposition;
use axum::Router;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use std::sync::Arc;

impl Api {
    pub(super) fn ready(&self) -> bool {
        !self.storage.is_stale()
            && !self.boards.failed()
            && self.storage.tx.capacity() > 0
            && !self.hub.is_draining()
            && !self.hub.is_lost()
            && !self.limiter.is_lost()
    }

    pub(crate) fn internal(self: &Arc<Self>) -> Router {
        Router::new()
            .route("/healthz", get(|| async { StatusCode::OK }))
            .route("/readyz", get(ready))
            .route("/metrics", get(metrics))
            .with_state(self.clone())
    }

    fn exposition(&self) -> Result<String, std::fmt::Error> {
        let mut page = Exposition::default();
        page.build(VERSION, REVISION)?;
        page.gauge("playdqmj1_ready", u8::from(self.ready()))?;
        page.gauge("playdqmj1_tcp_connections", self.sockets.open())?;
        page.gauge(
            "playdqmj1_websocket_connections",
            self.limiter.active_connections(),
        )?;
        page.gauge("playdqmj1_authenticated_sessions", self.hub.session_count())?;
        page.gauge("playdqmj1_players_online", self.limiter.active_players())?;
        page.gauge("playdqmj1_active_matches", self.hub.active_match_count())?;
        page.gauge("playdqmj1_storage_queue_depth", self.storage.queue_depth())?;
        page.counter("playdqmj1_storage_errors", self.storage.error_count())?;
        page.causes(
            "playdqmj1_erasures_postponed",
            &self.storage.postponements(),
        )?;
        page.counter("playdqmj1_api_requests", self.requests.value())?;
        page.counter("playdqmj1_api_limited", self.limited.value())?;
        page.counter("playdqmj1_api_failures", self.failures.value())?;
        page.causes("playdqmj1_rejections", &self.rejections())?;
        self.play(&mut page)?;
        self.durations(&mut page)?;
        Ok(page.finish())
    }

    fn play(&self, page: &mut Exposition) -> std::fmt::Result {
        let play = self.hub.metrics();
        page.gauge("playdqmj1_waiting_rooms", self.hub.waiting_room_count())?;
        page.counter("playdqmj1_match_resumes", play.resumes.value())?;
        page.counter("playdqmj1_battle_failures", play.battle_failures.value())?;
        page.causes("playdqmj1_matches_ended", &play.endings())?;
        page.causes("playdqmj1_frame_refusals", &play.refusals())?;
        page.causes("playdqmj1_websocket_evictions", &play.evictions())?;
        page.histogram("playdqmj1_turn_duration_seconds", &play.turns)
    }

    fn rejections(&self) -> [(&'static str, u64); 9] {
        let websocket = self.limiter.refusals();
        [
            ("tcp_capacity", self.sockets.refused()),
            ("websocket_capacity", websocket.capacity.value()),
            ("websocket_client", websocket.client.value()),
            ("websocket_player", websocket.player.value()),
            ("websocket_invalid_address", websocket.address.value()),
            ("http_client", self.limited.value()),
            ("http_capacity", self.saturated.value()),
            ("http_invalid_address", self.unidentified.value()),
            ("storage_queue", self.storage.refused_count()),
        ]
    }

    fn durations(&self, page: &mut Exposition) -> std::fmt::Result {
        let storage = self.storage.durations();
        page.histogram("playdqmj1_storage_commit_duration_seconds", &storage.commit)?;
        page.histogram(
            "playdqmj1_storage_publish_duration_seconds",
            &storage.publish,
        )?;
        page.histogram(
            "playdqmj1_leaderboard_edition_duration_seconds",
            self.boards.build_durations(),
        )
    }
}

async fn ready(State(api): State<Arc<Api>>) -> StatusCode {
    if api.ready() {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    }
}

async fn metrics(State(api): State<Arc<Api>>) -> Response {
    match api.exposition() {
        Ok(body) => (
            [
                (
                    header::CONTENT_TYPE,
                    "application/openmetrics-text; version=1.0.0; charset=utf-8",
                ),
                (header::CACHE_CONTROL, "no-store"),
            ],
            body,
        )
            .into_response(),
        Err(err) => {
            tracing::error!(error = %err, "failed to format metrics");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use playdqmj1_core::proto::ServerName;

    use super::*;
    use crate::config::{ServerConfig, StorageLocation};
    use crate::rules::LoadedRules;
    use crate::server::{TcpSlots, build_state};

    #[tokio::test]
    async fn readiness_needs_room_in_the_queue_and_a_built_leaderboard()
    -> Result<(), Box<dyn std::error::Error>> {
        let config = ServerConfig {
            server_name: Some(ServerName::parse("play.example.test")?),
            storage: StorageLocation::InMemory,
            db_queue_capacity: 4,
            ..ServerConfig::default()
        };
        let (_stop, stopped) = tokio::sync::watch::channel(false);
        let rules = LoadedRules::from_files(crate::tables::synthetic())?;
        let (state, _results) = build_state(&config, rules, stopped)?;
        let api = Api::new(&state, Arc::new(TcpSlots::new(1, Duration::from_secs(1))))?;
        assert!(api.ready());
        let permits = state.storage.tx.try_reserve_many(4)?;
        assert!(!api.ready());
        drop(permits);
        assert!(api.ready());
        api.boards.fail();
        assert!(!api.ready());
        state.storage.shutdown().await?;
        Ok(())
    }
}
