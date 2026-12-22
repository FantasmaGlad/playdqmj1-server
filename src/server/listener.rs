use std::io::{self, ErrorKind};
use std::net::SocketAddr;
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::Router;
use axum::extract::ConnectInfo;
use hyper::Request;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tower_service::Service;

const MAX_HEADER_BYTES: usize = 16 * 1024;
const REQUEST_DRAIN: Duration = Duration::from_secs(1);
const ACCEPT_PAUSE: Duration = Duration::from_millis(100);

#[derive(Debug)]
pub(crate) struct TcpSlots {
    slots: Arc<Semaphore>,
    capacity: u32,
    refused: AtomicU64,
}

impl TcpSlots {
    pub(super) fn new(capacity: u32) -> Self {
        Self {
            slots: Arc::new(Semaphore::new(capacity as usize)),
            capacity,
            refused: AtomicU64::new(0),
        }
    }

    pub(crate) fn open(&self) -> usize {
        (self.capacity as usize).saturating_sub(self.slots.available_permits())
    }

    fn admit(&self, stream: TcpStream) -> Option<Socket> {
        let Ok(slot) = Arc::clone(&self.slots).try_acquire_owned() else {
            self.refused.fetch_add(1, Ordering::Relaxed);
            tracing::debug!(capacity = self.capacity, "tcp connection limit reached");
            return None;
        };
        if let Err(err) = stream.set_nodelay(true) {
            tracing::warn!(error = %err, "failed to disable delayed segments");
        }
        Some(Socket {
            stream,
            _slot: slot,
        })
    }

    async fn drained(&self, limit: Duration) {
        if timeout(limit, self.slots.acquire_many(self.capacity))
            .await
            .is_err()
        {
            tracing::warn!(
                open = self.open(),
                "connections outlived the shutdown limit"
            );
        }
    }
}

#[derive(Debug)]
struct Socket {
    stream: TcpStream,
    _slot: OwnedSemaphorePermit,
}

impl AsyncRead for Socket {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl AsyncWrite for Socket {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn admitted_sockets_send_segments_at_once_and_free_their_slot()
    -> Result<(), Box<dyn std::error::Error>> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let slots = TcpSlots::new(1);
        let mut clients = Vec::new();
        let mut accepted = Vec::new();
        for _ in 0..2 {
            clients.push(TcpStream::connect(listener.local_addr()?).await?);
            accepted.push(listener.accept().await?.0);
        }
        let (second, first) = (accepted.pop().ok_or("second")?, accepted.pop());
        assert!(!second.nodelay()?);
        let socket = slots.admit(first.ok_or("first")?).ok_or("free slot")?;
        assert!(socket.stream.nodelay()?);
        assert!(slots.admit(second).is_none());
        assert_eq!(
            (slots.open(), slots.refused.load(Ordering::Relaxed)),
            (1, 1)
        );
        drop(socket);
        assert_eq!(slots.open(), 0);
        Ok(())
    }
}
