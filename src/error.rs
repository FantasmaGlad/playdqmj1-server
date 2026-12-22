use std::fmt;

use playdqmj1_core::formats::FormatError;
use playdqmj1_core::proto::{ProtoError, ProtocolErrorCode};
use playdqmj1_core::sim::SimError;

#[derive(Debug)]
pub enum ServerError {
    Io(std::io::Error),
    Format(FormatError),
    Proto(ProtoError),
    Sim(SimError),
    Db(rusqlite::Error),
    Config(String),
    Entropy(String),
    Rules(&'static str),
    SpeciesTableMissing,
    InvalidTeam(u16),
    RoomNotFound,
    RoomFull,
    SpectatorsDisabled,
    SelfMatchForbidden,
    NotInMatch,
    AlreadySubmitted,
    InvalidTurn { expected: u16, actual: u16 },
    InvalidAction(u16),
    StorageQueueFull,
    StorageClosed,
    LockPoisoned,
    Stopping,
}

impl ServerError {
    pub const fn protocol_code(&self) -> (ProtocolErrorCode, u16) {
        match self {
            Self::Proto(_) => (ProtocolErrorCode::MalformedFrame, 1),
            Self::InvalidTeam(detail) => (ProtocolErrorCode::InvalidTeam, *detail),
            Self::SpeciesTableMissing => (ProtocolErrorCode::InvalidTeam, 99),
            Self::RoomNotFound => (ProtocolErrorCode::RoomNotFound, 0),
            Self::RoomFull | Self::SpectatorsDisabled => (ProtocolErrorCode::RoomFull, 0),
            Self::SelfMatchForbidden => (ProtocolErrorCode::InvalidAction, 11),
            Self::NotInMatch => (ProtocolErrorCode::NotInMatch, 0),
            Self::AlreadySubmitted => (ProtocolErrorCode::InvalidAction, 12),
            Self::InvalidTurn { expected, .. } => (ProtocolErrorCode::InvalidTurn, *expected),
            Self::InvalidAction(detail) => (ProtocolErrorCode::InvalidAction, *detail),
            Self::Sim(_) => (ProtocolErrorCode::InvalidAction, 0xFFFF),
            Self::StorageQueueFull => (ProtocolErrorCode::RateLimited, 2),
            Self::Stopping => (ProtocolErrorCode::InternalError, 4),
            _ => (ProtocolErrorCode::InternalError, 0),
        }
    }
}

impl fmt::Display for ServerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "io error: {e}"),
            Self::Format(e) => write!(f, "format error: {e}"),
            Self::Proto(e) => write!(f, "protocol error: {e}"),
            Self::Sim(e) => write!(f, "simulation error: {e}"),
            Self::Db(e) => write!(f, "database error: {e}"),
            Self::Config(msg) => write!(f, "configuration error: {msg}"),
            Self::Entropy(msg) => write!(f, "entropy error: {msg}"),
            Self::Rules(msg) => write!(f, "rules table error: {msg}"),
            Self::SpeciesTableMissing => write!(f, "species table required for vanilla validation"),
            Self::InvalidTeam(code) => write!(f, "invalid roster (code {code})"),
            Self::RoomNotFound => write!(f, "room not found"),
            Self::RoomFull => write!(f, "room is full"),
            Self::SpectatorsDisabled => write!(f, "spectators disabled for room"),
            Self::SelfMatchForbidden => write!(f, "same identity cannot join both sides"),
            Self::NotInMatch => write!(f, "session is not in an active match"),
            Self::AlreadySubmitted => write!(f, "turn orders already submitted"),
            Self::InvalidTurn { expected, actual } => {
                write!(f, "unexpected turn {actual}, expected {expected}")
            }
            Self::InvalidAction(code) => write!(f, "invalid battle action (code {code})"),
            Self::StorageQueueFull => write!(f, "storage writer queue full"),
            Self::StorageClosed => write!(f, "storage writer closed"),
            Self::LockPoisoned => write!(f, "internal synchronization lock poisoned"),
            Self::Stopping => write!(f, "server stopping"),
        }
    }
}

impl std::error::Error for ServerError {}

impl From<std::io::Error> for ServerError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<FormatError> for ServerError {
    fn from(value: FormatError) -> Self {
        Self::Format(value)
    }
}

impl From<ProtoError> for ServerError {
    fn from(value: ProtoError) -> Self {
        Self::Proto(value)
    }
}

impl From<SimError> for ServerError {
    fn from(value: SimError) -> Self {
        Self::Sim(value)
    }
}

impl From<rusqlite::Error> for ServerError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(value)
    }
}
