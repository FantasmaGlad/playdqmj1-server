use std::fmt;

use playdqmj1_core::proto::{ProtoError, TeamFault};
use playdqmj1_core::sim::SimError;

use crate::rules::TableError;

#[derive(Debug)]
pub enum ServerError {
    Io(std::io::Error),
    Table(TableError),
    Team(TeamFault),
    Sim(SimError),
    Proto(ProtoError),
    Db(rusqlite::Error),
    Config(String),
    Entropy(String),
    StorageQueueFull,
    StorageClosed,
    LockPoisoned,
}

impl fmt::Display for ServerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "io error: {e}"),
            Self::Table(e) => write!(f, "battle table {e}"),
            Self::Team(fault) => write!(f, "team refused: {fault:?}"),
            Self::Sim(e) => write!(f, "battle error: {e}"),
            Self::Proto(e) => write!(f, "protocol error: {e}"),
            Self::Db(e) => write!(f, "database error: {e}"),
            Self::Config(msg) => write!(f, "configuration error: {msg}"),
            Self::Entropy(msg) => write!(f, "entropy error: {msg}"),
            Self::StorageQueueFull => write!(f, "storage writer queue full"),
            Self::StorageClosed => write!(f, "storage writer closed"),
            Self::LockPoisoned => write!(f, "internal synchronization lock poisoned"),
        }
    }
}

impl std::error::Error for ServerError {}

impl From<std::io::Error> for ServerError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<TableError> for ServerError {
    fn from(value: TableError) -> Self {
        Self::Table(value)
    }
}

impl From<TeamFault> for ServerError {
    fn from(value: TeamFault) -> Self {
        Self::Team(value)
    }
}

impl From<SimError> for ServerError {
    fn from(value: SimError) -> Self {
        Self::Sim(value)
    }
}

impl From<ProtoError> for ServerError {
    fn from(value: ProtoError) -> Self {
        Self::Proto(value)
    }
}

impl From<rusqlite::Error> for ServerError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(value)
    }
}
