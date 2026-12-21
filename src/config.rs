use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;

use playdqmj1_core::proto::MAX_POW_DIFFICULTY;

use crate::error::ServerError;

pub const DEFAULT_BIND_PORT: u16 = 8080;
pub const DEFAULT_MAX_CONNECTIONS: usize = 25_000;
pub const DEFAULT_MAX_PER_IP: usize = 16;
pub const DEFAULT_MAX_PER_KEY: usize = 4;
pub const DEFAULT_MAX_ROOMS: usize = 8_192;
pub const DEFAULT_MAX_QUEUE_SIZE: usize = 8_192;
pub const DEFAULT_MAX_SPECTATORS: usize = 32;
pub const DEFAULT_POW_DIFFICULTY: u8 = 12;
pub const DEFAULT_AUTH_TIMEOUT_SECS: u64 = 15;
pub const DEFAULT_TURN_TIMEOUT_SECS: u64 = 45;
pub const DEFAULT_SEND_TIMEOUT_SECS: u64 = 10;
pub const DEFAULT_MAX_FRAMES_PER_SEC: u32 = 30;
pub const DEFAULT_FRAME_BURST: u32 = 60;
pub const DEFAULT_DB_MAX_PAGE_COUNT: u32 = 65_536;
pub const DEFAULT_DB_BATCH_MS: u64 = 50;
pub const DEFAULT_DB_QUEUE_CAPACITY: usize = 4_096;
pub const DEFAULT_OUTBOUND_QUEUE: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageLocation {
    File(PathBuf),
    InMemory,
}

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub bind_addr: SocketAddr,
    pub storage: StorageLocation,
    pub data_dir: Option<PathBuf>,
    pub max_connections: usize,
    pub max_per_ip: usize,
    pub max_per_key: usize,
    pub max_rooms: usize,
    pub max_queue_size: usize,
    pub max_spectators_per_room: usize,
    pub pow_difficulty: u8,
    pub auth_timeout_secs: u64,
    pub turn_timeout_secs: u64,
    pub send_timeout_secs: u64,
    pub max_frames_per_sec: u32,
    pub frame_burst: u32,
    pub db_max_page_count: u32,
    pub db_batch_ms: u64,
    pub db_queue_capacity: usize,
    pub outbound_queue_capacity: usize,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), DEFAULT_BIND_PORT),
            storage: StorageLocation::File(PathBuf::from("playdqmj1.sqlite3")),
            data_dir: None,
            max_connections: DEFAULT_MAX_CONNECTIONS,
            max_per_ip: DEFAULT_MAX_PER_IP,
            max_per_key: DEFAULT_MAX_PER_KEY,
            max_rooms: DEFAULT_MAX_ROOMS,
            max_queue_size: DEFAULT_MAX_QUEUE_SIZE,
            max_spectators_per_room: DEFAULT_MAX_SPECTATORS,
            pow_difficulty: DEFAULT_POW_DIFFICULTY,
            auth_timeout_secs: DEFAULT_AUTH_TIMEOUT_SECS,
            turn_timeout_secs: DEFAULT_TURN_TIMEOUT_SECS,
            send_timeout_secs: DEFAULT_SEND_TIMEOUT_SECS,
            max_frames_per_sec: DEFAULT_MAX_FRAMES_PER_SEC,
            frame_burst: DEFAULT_FRAME_BURST,
            db_max_page_count: DEFAULT_DB_MAX_PAGE_COUNT,
            db_batch_ms: DEFAULT_DB_BATCH_MS,
            db_queue_capacity: DEFAULT_DB_QUEUE_CAPACITY,
            outbound_queue_capacity: DEFAULT_OUTBOUND_QUEUE,
        }
    }
}

impl ServerConfig {
    pub fn validate(&self) -> Result<(), ServerError> {
        if self.max_connections == 0
            || self.max_per_ip == 0
            || self.max_per_key == 0
            || self.max_rooms == 0
            || self.max_queue_size == 0
        {
            return Err(ServerError::Config(
                "connection and room limits must be positive".to_string(),
            ));
        }
        if self.auth_timeout_secs == 0
            || self.turn_timeout_secs == 0
            || self.send_timeout_secs == 0
            || self.db_batch_ms == 0
        {
            return Err(ServerError::Config(
                "timeout and batch intervals must be positive".to_string(),
            ));
        }
        if self.max_frames_per_sec == 0 || self.frame_burst == 0 {
            return Err(ServerError::Config(
                "frame rate limits must be positive".to_string(),
            ));
        }
        if self.pow_difficulty > MAX_POW_DIFFICULTY {
            return Err(ServerError::Config(format!(
                "pow_difficulty {} exceeds maximum {MAX_POW_DIFFICULTY}",
                self.pow_difficulty
            )));
        }
        if self.db_max_page_count < 64 {
            return Err(ServerError::Config(
                "db_max_page_count must be at least 64".to_string(),
            ));
        }
        if self.db_queue_capacity == 0 || self.outbound_queue_capacity == 0 {
            return Err(ServerError::Config(
                "queue capacities must be positive".to_string(),
            ));
        }
        Ok(())
    }

    pub fn from_env_and_args<I>(args: I) -> Result<Self, ServerError>
    where
        I: IntoIterator<Item = String>,
    {
        let mut cfg = Self::default();
        apply_env(&mut cfg)?;
        apply_args(&mut cfg, args)?;
        cfg.validate()?;
        Ok(cfg)
    }
}

fn apply_env(cfg: &mut ServerConfig) -> Result<(), ServerError> {
    if let Ok(val) = std::env::var("PLAYDQMJ1_BIND") {
        cfg.bind_addr = val
            .parse()
            .map_err(|_| ServerError::Config(format!("invalid PLAYDQMJ1_BIND: {val}")))?;
    }
    if let Ok(val) = std::env::var("PLAYDQMJ1_DB_PATH") {
        cfg.storage = parse_storage_location(&val);
    }
    if let Ok(val) = std::env::var("PLAYDQMJ1_DATA_DIR") {
        cfg.data_dir = Some(PathBuf::from(val));
    }
    if let Ok(val) = std::env::var("PLAYDQMJ1_POW_DIFFICULTY") {
        cfg.pow_difficulty = val
            .parse()
            .map_err(|_| ServerError::Config(format!("invalid PLAYDQMJ1_POW_DIFFICULTY: {val}")))?;
    }
    Ok(())
}

fn apply_args<I>(cfg: &mut ServerConfig, args: I) -> Result<(), ServerError>
where
    I: IntoIterator<Item = String>,
{
    let mut iter = args.into_iter();
    while let Some(flag) = iter.next() {
        let next_val = |name: &str, it: &mut I::IntoIter| -> Result<String, ServerError> {
            it.next()
                .ok_or_else(|| ServerError::Config(format!("missing value for {name}")))
        };
        match flag.as_str() {
            "--bind" => {
                let raw = next_val("--bind", &mut iter)?;
                cfg.bind_addr = raw
                    .parse()
                    .map_err(|_| ServerError::Config(format!("invalid --bind: {raw}")))?;
            }
            "--db" => {
                let raw = next_val("--db", &mut iter)?;
                cfg.storage = parse_storage_location(&raw);
            }
            "--data-dir" => {
                cfg.data_dir = Some(PathBuf::from(next_val("--data-dir", &mut iter)?));
            }
            "--pow-difficulty" => {
                let raw = next_val("--pow-difficulty", &mut iter)?;
                cfg.pow_difficulty = raw
                    .parse()
                    .map_err(|_| ServerError::Config(format!("invalid --pow-difficulty: {raw}")))?;
            }
            other => {
                return Err(ServerError::Config(format!("unknown argument: {other}")));
            }
        }
    }
    Ok(())
}

fn parse_storage_location(raw: &str) -> StorageLocation {
    if raw == ":memory:" {
        StorageLocation::InMemory
    } else {
        StorageLocation::File(PathBuf::from(raw))
    }
}
