mod admin;
mod boards;
mod response;
mod seeds;
mod status;

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::request::Parts;
use axum::http::{Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;

use crate::metrics::Counter;
use crate::net::limits::ConnectionLimiter;
use crate::net::peer::client_ip;
use crate::net::quota::{self, HttpQuota, QuotaError};
use crate::net::ws::WsState;
use crate::pvp::PvpHub;
use crate::server::TcpSlots;
use crate::storage::StorageHandle;
use boards::Boards;
use response::{Document, Problem, Result, SHARED, allow_cross_origin};
use status::{Activity, StatusBoard};

pub use boards::Query;
pub use response::matches_tag;

const SPEC: &[u8] = include_bytes!("openapi.json");

#[derive(Debug)]
pub(crate) struct Api {
    storage: StorageHandle,
    hub: PvpHub,
    limiter: ConnectionLimiter,
    trusted_proxy: Option<IpAddr>,
    quota: HttpQuota,
    boards: Boards,
    status: StatusBoard,
    spec: Document,
    sockets: Arc<TcpSlots>,
    requests: Counter,
    limited: Counter,
    saturated: Counter,
    unidentified: Counter,
    failures: Counter,
}

impl Api {
    pub(crate) fn new(
        ws: &WsState,
        sockets: Arc<TcpSlots>,
    ) -> std::result::Result<Arc<Self>, crate::ServerError> {
        Self::build(ws, sockets).map(Arc::new).map_err(|_| {
            crate::ServerError::Config("failed to prepare public documents".to_owned())
        })
    }

    fn build(ws: &WsState, sockets: Arc<TcpSlots>) -> Result<Self> {
        Ok(Self {
            storage: ws.storage.clone(),
            hub: ws.hub.clone(),
            limiter: ws.limiter.clone(),
            trusted_proxy: ws.trusted_proxy,
            quota: HttpQuota::default(),
            boards: Boards::new(&ws.storage)?,
            status: StatusBoard::new(Activity {
                ready: true,
                players: 0,
                matches: 0,
            })?,
            spec: Document::new(Bytes::from_static(SPEC))?,
            sockets,
            requests: Counter::default(),
            limited: Counter::default(),
            saturated: Counter::default(),
            unidentified: Counter::default(),
            failures: Counter::default(),
        })
    }

    pub(crate) fn public(self: &Arc<Self>) -> Router {
        Router::new()
            .route("/api/v1", any(handle))
            .route("/api/v1/", any(handle))
            .route("/api/v1/{*path}", any(handle))
            .with_state(self.clone())
    }

    pub(crate) fn publish(
        self: &Arc<Self>,
        shutdown: tokio::sync::watch::Receiver<bool>,
    ) -> tokio::task::JoinHandle<()> {
        let api = Arc::clone(self);
        tokio::spawn(async move {
            tokio::join!(
                api.boards.run(&api.storage, shutdown.clone()),
                api.status.run(|| api.activity(), shutdown),
            );
        })
    }

    fn activity(&self) -> Activity {
        Activity {
            ready: self.ready(),
            players: self.limiter.active_players(),
            matches: self.hub.active_match_count(),
        }
    }

    async fn route(&self, req: &Parts) -> Result<Response> {
        if !matches!(req.method, Method::GET | Method::HEAD) {
            return Err(Problem(
                StatusCode::METHOD_NOT_ALLOWED,
                "method-not-allowed",
            ));
        }
        let headers = &req.headers;
        if headers.contains_key(header::TRANSFER_ENCODING)
            || headers
                .get(header::CONTENT_LENGTH)
                .is_some_and(|l| l != "0")
        {
            return Err(Problem(StatusCode::PAYLOAD_TOO_LARGE, "unexpected-body"));
        }
        let path = req.uri.path();
        let query = req.uri.query();
        if path == "/api/v1/leaderboards" {
            let params = query.and_then(Query::parse).ok_or(Problem::INVALID)?;
            return self.boards.respond(Some(params), headers, &self.storage);
        }
        if query.is_some() {
            return Err(Problem::INVALID);
        }
        if let Some(match_id) = seeds::requested_match(path) {
            return seeds::respond(match_id, headers, &self.storage).await;
        }
        match path {
            "/api/v1" | "/api/v1/" => Ok(Document::new(Bytes::from_static(
                br#"{"openapi":"/api/v1/openapi.json"}"#,
            ))?
            .respond(headers, SHARED)),
            "/api/v1/openapi.json" => Ok(self
                .spec
                .respond(headers, "public, max-age=300, must-revalidate")),
            "/api/v1/status" => Ok(self.status.respond(headers)),
            "/api/v1/stats" => self.boards.respond(None, headers, &self.storage),
            "/api/v1/replays" => Ok(Document::new(Bytes::from_static(
                br#"{"available":false,"items":[],"nextCursor":null}"#,
            ))?
            .respond(headers, SHARED)),
            _ => Err(Problem(StatusCode::NOT_FOUND, "not-found")),
        }
    }

    async fn serve(&self, ip: IpAddr, req: &Parts) -> Result<Response> {
        let Ok(ip) = client_ip(ip, self.trusted_proxy, &req.headers) else {
            self.unidentified.increment();
            let mut response =
                Problem(StatusCode::BAD_REQUEST, "invalid-client-address").into_response();
            quota::write_policy(response.headers_mut());
            return Ok(response);
        };
        match self.quota.acquire(ip) {
            Ok(permit) => {
                let mut res = self
                    .route(req)
                    .await
                    .unwrap_or_else(IntoResponse::into_response);
                let shared = res
                    .headers()
                    .get(header::CACHE_CONTROL)
                    .is_some_and(|v| v.as_bytes().starts_with(b"public,"));
                permit
                    .write_headers(res.headers_mut(), shared)
                    .map_err(|_| Problem::INTERNAL)?;
                Ok(res)
            }
            Err(err) => {
                let problem = if matches!(err, QuotaError::Limited { .. }) {
                    self.limited.increment();
                    Problem(StatusCode::TOO_MANY_REQUESTS, "rate-limited")
                } else {
                    self.saturated.increment();
                    Problem::UNAVAILABLE
                };
                let mut res = problem.into_response();
                err.write_headers(res.headers_mut())
                    .map_err(|_| Problem::INTERNAL)?;
                Ok(res)
            }
        }
    }
}

async fn handle(
    State(api): State<Arc<Api>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    req: Request,
) -> Response {
    api.requests.increment();
    let (req, _unread) = req.into_parts();
    let mut response = api
        .serve(peer.ip(), &req)
        .await
        .unwrap_or_else(IntoResponse::into_response);
    allow_cross_origin(response.headers_mut());
    if response.status().is_server_error() {
        api.failures.increment();
    }
    response
}
