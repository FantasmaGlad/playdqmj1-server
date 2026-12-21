use super::Api;
use axum::Router;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::get;
use std::sync::Arc;
use std::sync::atomic::Ordering;

impl Api {
    pub(super) fn ready(&self) -> bool {
        !self.storage.is_stale() && !self.boards.failed() && self.storage.tx.capacity() > 0
    }

    pub(crate) fn internal(self: &Arc<Self>) -> Router {
        Router::new()
            .route("/healthz", get(|| async { StatusCode::OK }))
            .route("/readyz", get(ready))
            .route("/metrics", get(metrics))
            .with_state(self.clone())
    }
}

async fn ready(State(api): State<Arc<Api>>) -> StatusCode {
    if api.ready() {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    }
}

async fn metrics(State(api): State<Arc<Api>>) -> impl IntoResponse {
    let body = format!(
        concat!(
            "# TYPE playdqmj1_ready gauge\nplaydqmj1_ready {}\n",
            "# TYPE playdqmj1_websocket_connections gauge\nplaydqmj1_websocket_connections {}\n",
            "# TYPE playdqmj1_authenticated_sessions gauge\nplaydqmj1_authenticated_sessions {}\n",
            "# TYPE playdqmj1_players_online gauge\nplaydqmj1_players_online {}\n",
            "# TYPE playdqmj1_active_matches gauge\nplaydqmj1_active_matches {}\n",
            "# TYPE playdqmj1_storage_queue_depth gauge\nplaydqmj1_storage_queue_depth {}\n",
            "# TYPE playdqmj1_storage_errors counter\nplaydqmj1_storage_errors_total {}\n",
            "# TYPE playdqmj1_api_requests counter\nplaydqmj1_api_requests_total {}\n",
            "# TYPE playdqmj1_api_limited counter\nplaydqmj1_api_limited_total {}\n",
            "# TYPE playdqmj1_api_failures counter\nplaydqmj1_api_failures_total {}\n",
            "# EOF\n"
        ),
        u8::from(api.ready()),
        api.limiter.active_connections(),
        api.hub.active_location_count(),
        api.limiter.active_players(),
        api.hub.active_match_count(),
        api.storage.queue_depth(),
        api.storage.error_count(),
        api.requests.load(Ordering::Relaxed),
        api.limited.load(Ordering::Relaxed),
        api.failures.load(Ordering::Relaxed)
    );
    (
        [
            (
                header::CONTENT_TYPE,
                "application/openmetrics-text; version=1.0.0; charset=utf-8",
            ),
            (header::CACHE_CONTROL, "no-store"),
        ],
        body,
    )
}
