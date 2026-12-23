use playdqmj1_core::proto::{
    ActionFault, ErrorDetail, ProtocolErrorCode, ProtocolErrorFrame, ServerMessage, TeamFault,
};
use playdqmj1_core::sim::SimError;

use crate::error::ServerError;

const FULL_SERVER_RETRY_MS: u32 = 5_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    Team(TeamFault),
    Action(ActionFault),
    WrongTurn { expected: u16 },
    NotInMatch,
    RoomNotFound,
    RoomClosed,
    RoomFull,
    SpectatorsRefused,
    ServerFull,
    AlreadyEngaged,
    NothingToResume,
    RepeatedLogin,
    Draining,
    Internal,
}

impl Refusal {
    pub const fn code(self) -> (ProtocolErrorCode, ErrorDetail) {
        let other = ErrorDetail::Other;
        match self {
            Self::Team(fault) => (ProtocolErrorCode::InvalidTeam, ErrorDetail::Team(fault)),
            Self::Action(fault) => (ProtocolErrorCode::InvalidAction, ErrorDetail::Action(fault)),
            Self::WrongTurn { expected } => (ProtocolErrorCode::InvalidTurn, other(expected)),
            Self::NotInMatch => (ProtocolErrorCode::NotInMatch, other(0)),
            Self::RoomNotFound => (ProtocolErrorCode::RoomNotFound, other(0)),
            Self::RoomClosed => (ProtocolErrorCode::RoomNotFound, other(1)),
            Self::RoomFull => (ProtocolErrorCode::RoomFull, other(0)),
            Self::SpectatorsRefused => (ProtocolErrorCode::RoomFull, other(1)),
            Self::ServerFull => (ProtocolErrorCode::RoomFull, other(2)),
            Self::AlreadyEngaged => (ProtocolErrorCode::AlreadyEngaged, other(0)),
            Self::NothingToResume => (ProtocolErrorCode::NothingToResume, other(0)),
            Self::RepeatedLogin => (ProtocolErrorCode::AuthFailed, other(3)),
            Self::Draining => (ProtocolErrorCode::Draining, other(0)),
            Self::Internal => (ProtocolErrorCode::InternalError, other(0)),
        }
    }

    pub(super) const fn answer(self, frame_kind: u8) -> ServerMessage<'static> {
        let (code, detail) = self.code();
        ServerMessage::Error(ProtocolErrorFrame {
            code,
            detail,
            frame_kind,
            retry_after_ms: match self {
                Self::ServerFull => FULL_SERVER_RETRY_MS,
                _ => 0,
            },
        })
    }
}

impl From<ServerError> for Refusal {
    fn from(err: ServerError) -> Self {
        if let ServerError::Team(fault) = err {
            return Self::Team(fault);
        }
        if !matches!(err, ServerError::LockPoisoned) {
            tracing::error!(error = %err, "player request failed");
        }
        Self::Internal
    }
}

impl From<SimError> for Refusal {
    fn from(err: SimError) -> Self {
        if let Some(fault) = ActionFault::from_order_error(err) {
            return Self::Action(fault);
        }
        tracing::error!(error = %err, "order refused without a fault of the player");
        Self::Internal
    }
}
