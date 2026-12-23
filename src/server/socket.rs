use std::io::{self, ErrorKind};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::{Sleep, sleep, timeout};

use crate::metrics::Counter;

#[derive(Debug)]
pub(crate) struct TcpSlots {
    slots: Arc<Semaphore>,
    capacity: u32,
    stall_limit: Duration,
    refused: Counter,
}

impl TcpSlots {
    pub(crate) fn new(capacity: u32, stall_limit: Duration) -> Self {
        Self {
            slots: Arc::new(Semaphore::new(capacity as usize)),
            capacity,
            stall_limit,
            refused: Counter::default(),
        }
    }

    pub(crate) fn open(&self) -> usize {
        (self.capacity as usize).saturating_sub(self.slots.available_permits())
    }

    pub(crate) fn refused(&self) -> u64 {
        self.refused.value()
    }

    pub(super) fn admit(&self, stream: TcpStream) -> Option<Socket> {
        let Ok(slot) = Arc::clone(&self.slots).try_acquire_owned() else {
            self.refused.increment();
            tracing::debug!(capacity = self.capacity, "tcp connection limit reached");
            return None;
        };
        if let Err(err) = stream.set_nodelay(true) {
            tracing::warn!(error = %err, "failed to disable delayed segments");
        }
        Some(Socket {
            stream,
            stall_limit: self.stall_limit,
            stall: None,
            _slot: slot,
        })
    }

    pub(super) async fn drained(&self, limit: Duration) {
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
pub(super) struct Socket {
    stream: TcpStream,
    stall_limit: Duration,
    stall: Option<Pin<Box<Sleep>>>,
    _slot: OwnedSemaphorePermit,
}

impl Socket {
    fn bound_stall(
        &mut self,
        cx: &mut Context<'_>,
        written: Poll<io::Result<usize>>,
    ) -> Poll<io::Result<usize>> {
        if written.is_ready() {
            self.stall = None;
            return written;
        }
        let limit = self.stall_limit;
        self.stall
            .get_or_insert_with(|| Box::pin(sleep(limit)))
            .as_mut()
            .poll(cx)
            .map(|()| Err(ErrorKind::TimedOut.into()))
    }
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
        let written = Pin::new(&mut self.stream).poll_write(cx, buf);
        self.bound_stall(cx, written)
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
        let written = Pin::new(&mut self.stream).poll_write_vectored(cx, bufs);
        self.bound_stall(cx, written)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    const PATIENCE: Duration = Duration::from_secs(5);

    async fn connect(count: usize) -> io::Result<Vec<(TcpStream, TcpStream)>> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let mut pairs = Vec::new();
        for _ in 0..count {
            let client = TcpStream::connect(listener.local_addr()?).await?;
            pairs.push((client, listener.accept().await?.0));
        }
        Ok(pairs)
    }

    #[tokio::test]
    async fn admitted_sockets_send_segments_at_once_and_free_their_slot()
    -> Result<(), Box<dyn Error>> {
        let slots = TcpSlots::new(1, PATIENCE);
        let mut pairs = connect(2).await?;
        let (_second_client, second) = pairs.pop().ok_or("second pair")?;
        let (_first_client, first) = pairs.pop().ok_or("first pair")?;
        assert!(!second.nodelay()?);
        let socket = slots.admit(first).ok_or("free slot")?;
        assert!(socket.stream.nodelay()?);
        assert!(slots.admit(second).is_none());
        assert_eq!((slots.open(), slots.refused()), (1, 1));
        drop(socket);
        assert_eq!(slots.open(), 0);
        Ok(())
    }

    #[tokio::test]
    async fn only_a_reader_that_stops_ends_a_transfer() -> Result<(), Box<dyn Error>> {
        const LIMIT: Duration = Duration::from_secs(1);
        let slots = TcpSlots::new(1, LIMIT);
        let (mut client, server) = connect(1).await?.pop().ok_or("pair")?;
        let mut socket = slots.admit(server).ok_or("free slot")?;
        let transfer = tokio::spawn(async move {
            let chunk = vec![0; 64 << 10];
            for _ in 0..1_024 {
                socket.write_all(&chunk).await?;
            }
            Ok::<_, io::Error>(())
        });
        let mut buffer = vec![0u8; 1 << 20];
        for _ in 0..5 {
            sleep(LIMIT / 4).await;
            client.read_exact(&mut buffer).await?;
        }
        assert!(!transfer.is_finished());
        let ended = timeout(PATIENCE, transfer).await??;
        assert_eq!(ended.map_err(|err| err.kind()), Err(ErrorKind::TimedOut));
        assert_eq!(slots.open(), 0);
        Ok(())
    }

    #[tokio::test]
    async fn an_open_socket_delays_the_shutdown_no_longer_than_its_limit()
    -> Result<(), Box<dyn Error>> {
        let slots = TcpSlots::new(2, PATIENCE);
        let (_client, server) = connect(1).await?.pop().ok_or("pair")?;
        let _socket = slots.admit(server).ok_or("free slot")?;
        timeout(PATIENCE, slots.drained(Duration::from_millis(20))).await?;
        assert_eq!(slots.open(), 1);
        Ok(())
    }
}
