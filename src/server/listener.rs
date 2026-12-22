use std::io::{self, ErrorKind};
use std::net::SocketAddr;
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::ConnectInfo;
use hyper::Request;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tower_service::Service;

use super::socket::{Socket, TcpSlots};

const MAX_HEADER_BYTES: usize = 16 * 1024;
const REQUEST_DRAIN: Duration = Duration::from_secs(1);
const ACCEPT_PAUSE: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Copy)]
pub(super) struct HttpTiming {
    pub header_read: Duration,
    pub shutdown: Duration,
}

pub(super) fn spawn_http_server(
    listener: TcpListener,
    app: Router,
    slots: Arc<TcpSlots>,
    timing: HttpTiming,
    mut shutdown: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let accepted = tokio::select! {
                biased;
                () = stopped(&mut shutdown) => break,
                accepted = listener.accept() => accepted,
            };
            match accepted {
                Ok((stream, peer)) => {
                    if let Some(socket) = slots.admit(stream) {
                        let (app, shutdown) = (app.clone(), shutdown.clone());
                        tokio::spawn(serve(socket, peer, app, timing.header_read, shutdown));
                    }
                }
                Err(err) if concerns_one_peer(&err) => {}
                Err(err) => {
                    tracing::error!(error = %err, "failed to accept a tcp connection");
                    tokio::time::sleep(ACCEPT_PAUSE).await;
                }
            }
        }
        drop(listener);
        slots.drained(timing.shutdown).await;
    })
}

async fn stopped(shutdown: &mut watch::Receiver<bool>) {
    let _ = shutdown.wait_for(|&stopped| stopped).await;
}

fn concerns_one_peer(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        ErrorKind::ConnectionAborted | ErrorKind::ConnectionRefused | ErrorKind::ConnectionReset
    )
}

async fn serve(
    socket: Socket,
    peer: SocketAddr,
    app: Router,
    header_read: Duration,
    mut shutdown: watch::Receiver<bool>,
) {
    let service = service_fn(move |mut request: Request<Incoming>| {
        request.extensions_mut().insert(ConnectInfo(peer));
        app.clone().call(request)
    });
    let mut connection = pin!(
        http1::Builder::new()
            .timer(TokioTimer::new())
            .header_read_timeout(header_read)
            .max_buf_size(MAX_HEADER_BYTES)
            .serve_connection(TokioIo::new(socket), service)
            .with_upgrades()
    );
    let served = tokio::select! {
        served = connection.as_mut() => Ok(served),
        () = stopped(&mut shutdown) => {
            connection.as_mut().graceful_shutdown();
            timeout(REQUEST_DRAIN, connection).await
        }
    };
    if let Ok(Err(err)) = served {
        tracing::debug!(%peer, error = %err, "http connection closed");
    }
}
