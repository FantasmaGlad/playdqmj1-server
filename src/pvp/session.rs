use std::sync::{Arc, OnceLock};

use axum::body::Bytes;
use playdqmj1_core::proto::{
    KeyId, MAX_SERVER_FRAME, ProtoError, ServerMessage, encode_server_frame,
};
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{Notify, mpsc};

use crate::auth::Player;

pub type SessionId = u64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Eviction {
    QueueFull,
    Stalled,
    FrameRate,
    Idle,
    Replaced,
    Unsendable,
}

impl Eviction {
    pub(crate) const ALL: [Self; 6] = [
        Self::QueueFull,
        Self::Stalled,
        Self::FrameRate,
        Self::Idle,
        Self::Replaced,
        Self::Unsendable,
    ];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::QueueFull => "queue_full",
            Self::Stalled => "stalled",
            Self::FrameRate => "frame_rate",
            Self::Idle => "idle",
            Self::Replaced => "replaced",
            Self::Unsendable => "unsendable",
        }
    }
}

#[derive(Debug)]
struct Link {
    id: SessionId,
    player: Player,
    frames: mpsc::Sender<Bytes>,
    eviction: OnceLock<Eviction>,
    evicted: Notify,
}

#[derive(Debug, Clone)]
pub struct Session(Arc<Link>);

impl Session {
    pub(super) fn open(
        id: SessionId,
        player: Player,
        waiting_frames: usize,
    ) -> (Self, mpsc::Receiver<Bytes>) {
        let (frames, received) = mpsc::channel(waiting_frames);
        let link = Link {
            id,
            player,
            frames,
            eviction: OnceLock::new(),
            evicted: Notify::new(),
        };
        (Self(Arc::new(link)), received)
    }

    pub fn id(&self) -> SessionId {
        self.0.id
    }

    pub fn player(&self) -> &Player {
        &self.0.player
    }

    pub fn key_id(&self) -> KeyId {
        self.0.player.key_id
    }

    pub fn send(&self, message: &ServerMessage<'_>) {
        broadcast([self], || encode(message));
    }

    pub fn evict(&self, cause: Eviction) {
        if self.0.eviction.set(cause).is_ok() {
            self.0.evicted.notify_one();
        }
    }

    pub async fn evicted(&self) -> Eviction {
        loop {
            if let Some(&cause) = self.0.eviction.get() {
                return cause;
            }
            self.0.evicted.notified().await;
        }
    }

    fn forward(&self, frame: Bytes) {
        if let Err(TrySendError::Full(_)) = self.0.frames.try_send(frame) {
            self.evict(Eviction::QueueFull);
        }
    }
}

pub(super) fn broadcast<'s>(
    recipients: impl IntoIterator<Item = &'s Session>,
    encode: impl FnOnce() -> Result<Bytes, ProtoError>,
) {
    let mut recipients = recipients.into_iter().peekable();
    if recipients.peek().is_none() {
        return;
    }
    match encode() {
        Ok(frame) => {
            while let Some(session) = recipients.next() {
                if recipients.peek().is_none() {
                    return session.forward(frame);
                }
                session.forward(frame.clone());
            }
        }
        Err(err) => {
            tracing::error!(error = %err, "server frame cannot be encoded");
            recipients.for_each(|session| session.evict(Eviction::Unsendable));
        }
    }
}

pub(crate) fn encode(message: &ServerMessage<'_>) -> Result<Bytes, ProtoError> {
    let mut buffer = [0; MAX_SERVER_FRAME];
    let length = encode_server_frame(message, &mut buffer)?;
    Ok(Bytes::copy_from_slice(&buffer[..length]))
}
