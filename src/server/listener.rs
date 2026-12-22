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
                Err(err) => {
                    if let Some(pause) = pause_after(&err) {
                        tracing::error!(error = %err, "failed to accept a tcp connection");
                        tokio::time::sleep(pause).await;
                    }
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

fn pause_after(err: &io::Error) -> Option<Duration> {
    let concerns_one_peer = matches!(
        err.kind(),
        ErrorKind::ConnectionAborted | ErrorKind::ConnectionRefused | ErrorKind::ConnectionReset
    );
    (!concerns_one_peer).then_some(ACCEPT_PAUSE)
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

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    use super::*;

    const PATIENCE: Duration = Duration::from_secs(2);
    const LIMIT: Duration = Duration::from_millis(50);

    #[test]
    fn only_errors_of_the_listener_itself_pause_it() {
        for kind in [
            ErrorKind::ConnectionAborted,
            ErrorKind::ConnectionRefused,
            ErrorKind::ConnectionReset,
        ] {
            assert_eq!(pause_after(&kind.into()), None, "{kind}");
        }
        let exhausted = io::Error::other("too many open files");
        assert_eq!(pause_after(&exhausted), Some(ACCEPT_PAUSE));
    }

    #[tokio::test]
    async fn connections_without_a_complete_header_end_at_the_limit()
    -> Result<(), Box<dyn std::error::Error>> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let (stop, stopped) = watch::channel(false);
        let timing = HttpTiming {
            header_read: LIMIT,
            shutdown: LIMIT,
        };
        let slots = Arc::new(TcpSlots::new(4, PATIENCE));
        let server = spawn_http_server(listener, Router::new(), slots, timing, stopped);
        let answered = "GET / HTTP/1.1\r\nHost: localhost\r\n\r\n";
        for (sent, replies) in [("", 0), ("GET / HTTP/1.1\r\n", 0), (answered, 1)] {
            let mut client = TcpStream::connect(address).await?;
            client.write_all(sent.as_bytes()).await?;
            let mut reply = String::new();
            timeout(PATIENCE, client.read_to_string(&mut reply)).await??;
            assert_eq!(reply.matches("HTTP/1.1 404").count(), replies, "{sent:?}");
        }
        stop.send(true)?;
        timeout(PATIENCE, server).await??;
        Ok(())
    }
}
