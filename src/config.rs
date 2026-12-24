#[cfg(test)]
mod revision;
mod settings;

use std::ffi::OsString;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;

use playdqmj1_core::proto::ServerName;

use crate::error::ServerError;
use crate::net::peer::is_unicast;

const DEFAULT_MAX_CONNECTIONS: usize = 25_000;
const DEFAULT_IDLE_TIMEOUT_SECS: u64 = 45;
const DEFAULT_DB_MAX_PAGE_COUNT: u32 = 65_536;
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const REVISION: &str = env!("PLAYDQMJ1_BUILD_REVISION");

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageLocation {
    File(PathBuf),
    InMemory,
}

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub server_name: Option<ServerName>,
    pub bind_addr: SocketAddr,
    pub admin_bind_addr: SocketAddr,
    pub trusted_proxy: Option<IpAddr>,
    pub storage: StorageLocation,
    pub data_dir: Option<PathBuf>,
    pub max_connections: usize,
    pub max_tcp_connections: u32,
    pub max_per_ip: usize,
    pub max_per_key: usize,
    pub max_rooms: usize,
    pub max_matches: usize,
    pub max_spectators_per_room: usize,
    pub pow_difficulty: u8,
    pub auth_timeout_secs: u64,
    pub turn_timeout_secs: u64,
    pub resume_timeout_secs: u64,
    pub room_timeout_secs: u64,
    pub rematch_timeout_secs: u64,
    pub send_timeout_secs: u64,
    pub ping_interval_secs: u64,
    pub idle_timeout_secs: u64,
    pub header_timeout_secs: u64,
    pub drain_timeout_secs: u64,
    pub shutdown_timeout_secs: u64,
    pub max_frames_per_sec: u32,
    pub frame_burst: u32,
    pub db_max_page_count: u32,
    pub db_batch_ms: u64,
    pub db_recovery_ms: u64,
    pub db_queue_capacity: usize,
    pub retention_days: u64,
    pub outbound_queue_capacity: usize,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            server_name: None,
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8080),
            admin_bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 9090),
            trusted_proxy: None,
            storage: StorageLocation::File(PathBuf::from("playdqmj1.sqlite3")),
            data_dir: None,
            max_connections: DEFAULT_MAX_CONNECTIONS,
            max_tcp_connections: 30_000,
            max_per_ip: 16,
            max_per_key: 4,
            max_rooms: 8_192,
            max_matches: DEFAULT_MAX_CONNECTIONS / 2,
            max_spectators_per_room: 32,
            pow_difficulty: 12,
            auth_timeout_secs: 15,
            turn_timeout_secs: 45,
            resume_timeout_secs: 60,
            room_timeout_secs: 600,
            rematch_timeout_secs: 60,
            send_timeout_secs: 10,
            ping_interval_secs: 20,
            idle_timeout_secs: DEFAULT_IDLE_TIMEOUT_SECS,
            header_timeout_secs: 10,
            drain_timeout_secs: 30,
            shutdown_timeout_secs: 10,
            max_frames_per_sec: 30,
            frame_burst: 60,
            db_max_page_count: DEFAULT_DB_MAX_PAGE_COUNT,
            db_batch_ms: 50,
            db_recovery_ms: 1_000,
            db_queue_capacity: 4_096,
            retention_days: 365,
            outbound_queue_capacity: 64,
        }
    }
}

impl ServerConfig {
    pub fn public_name(&self) -> Result<ServerName, ServerError> {
        self.server_name.ok_or_else(|| {
            ServerError::Config(
                "missing --server-name or PLAYDQMJ1_SERVER_NAME for the public name".to_string(),
            )
        })
    }

    pub fn validate(&self) -> Result<(), ServerError> {
        self.public_name()?;
        self.validate_addresses()?;
        settings::check_bounds(self)?;
        if usize::try_from(self.max_tcp_connections).is_ok_and(|tcp| tcp < self.max_connections) {
            return Err(ServerError::Config(
                "max_tcp_connections must cover max_connections".to_string(),
            ));
        }
        if self.idle_timeout_secs <= self.ping_interval_secs {
            return Err(ServerError::Config(
                "idle_timeout_secs must exceed ping_interval_secs".to_string(),
            ));
        }
        Ok(())
    }

    fn validate_addresses(&self) -> Result<(), ServerError> {
        if !self.admin_bind_addr.ip().is_loopback() {
            return Err(ServerError::Config(
                "admin bind address must be loopback".to_string(),
            ));
        }
        if self.trusted_proxy.is_some_and(|ip| !is_unicast(ip)) {
            return Err(ServerError::Config(
                "trusted proxy must be a unicast IP address".to_string(),
            ));
        }
        Ok(())
    }

    pub fn from_env_and_args<I>(args: I) -> Result<Self, ServerError>
    where
        I: IntoIterator<Item = OsString>,
    {
        let mut cfg = Self::default();
        settings::apply_env(&mut cfg, |name| std::env::var_os(name))?;
        settings::apply_args(&mut cfg, args)?;
        cfg.validate()?;
        Ok(cfg)
    }
}

pub fn information(args: &[OsString]) -> Option<String> {
    args.iter().step_by(2).find_map(|argument| {
        if argument == "--help" || argument == "-h" {
            Some(settings::usage())
        } else if argument == "--version" || argument == "-V" {
            Some(format!("playdqmj1-server {VERSION}+{REVISION}"))
        } else {
            None
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named() -> ServerConfig {
        ServerConfig {
            server_name: ServerName::parse("play.example.test").ok(),
            ..ServerConfig::default()
        }
    }

    #[test]
    fn a_public_name_is_required_in_the_form_that_players_sign() -> Result<(), ServerError> {
        let mut cfg = ServerConfig::default();
        assert!(cfg.validate().is_err());
        for name in [
            "Play.example.test",
            "https://play.example.test",
            "play.example.test/ws",
            "[::1]:8080",
            "play.example.test:0",
            "play.example.test:80",
            "play.example.test:443",
            "",
        ] {
            let args = ["--server-name", name].map(OsString::from);
            assert!(settings::apply_args(&mut cfg, args).is_err(), "{name}");
        }
        for name in ["play.example.test", "localhost:8080", "192.0.2.1"] {
            let args = ["--server-name", name].map(OsString::from);
            settings::apply_args(&mut cfg, args)?;
            cfg.validate()?;
            assert_eq!(cfg.public_name()?.as_str(), name);
        }
        Ok(())
    }

    fn configured(args: &[&str]) -> Result<ServerConfig, ServerError> {
        let mut cfg = named();
        settings::apply_args(&mut cfg, args.iter().map(OsString::from))?;
        cfg.validate()?;
        Ok(cfg)
    }

    #[test]
    fn network_defaults_only_enable_loopback_listeners() -> Result<(), Box<dyn std::error::Error>> {
        let defaults = configured(&[])?;
        assert_eq!(defaults.bind_addr, "127.0.0.1:8080".parse()?);
        assert_eq!(defaults.admin_bind_addr, "127.0.0.1:9090".parse()?);
        assert_eq!(defaults.trusted_proxy, None);
        let cfg = configured(&[
            "--bind",
            "0.0.0.0:80",
            "--admin-bind",
            "[::1]:0",
            "--trusted-proxy",
            "192.0.2.1",
        ])?;
        assert_eq!(cfg.bind_addr, "0.0.0.0:80".parse()?);
        assert_eq!(cfg.admin_bind_addr, "[::1]:0".parse()?);
        assert_eq!(cfg.trusted_proxy, Some("192.0.2.1".parse()?));
        Ok(())
    }

    #[test]
    fn invalid_proxy_or_admin_bind_is_rejected() {
        for addr in ["0.0.0.0:80", "[::]:0", "192.0.2.1:9090", "127.0.0.1"] {
            assert!(configured(&["--admin-bind", addr]).is_err());
        }
        for proxy in [
            "0.0.0.0",
            "::",
            "224.0.0.1",
            "255.255.255.255",
            "192.0.2.1/24",
            "localhost",
            "192.0.2.1:80",
        ] {
            assert!(configured(&["--trusted-proxy", proxy]).is_err());
        }
        assert!(configured(&["--trusted-proxy"]).is_err());
        assert!(configured(&["--admin-bind"]).is_err());
    }

    #[test]
    fn the_installer_accepts_the_largest_database() {
        const PAGE_BYTES: u32 = 4_096;
        let bytes = DEFAULT_DB_MAX_PAGE_COUNT * PAGE_BYTES;
        let installer = include_str!("../deploy/playdqmj1-install");
        assert!(installer.contains(&format!("\nreadonly MAX_DATABASE_BYTES={bytes}\n")));
    }

    #[test]
    fn limits_and_timeouts_are_adjustable_within_bounds() -> Result<(), ServerError> {
        let cfg = configured(&[
            "--max-connections",
            "20000",
            "--max-tcp-connections",
            "20500",
            "--max-rooms",
            "1000",
            "--turn-timeout",
            "60",
            "--header-timeout",
            "5",
            "--shutdown-timeout",
            "20",
        ])?;
        assert_eq!(
            (cfg.max_connections, cfg.max_tcp_connections),
            (20_000, 20_500)
        );
        assert_eq!((cfg.max_rooms, cfg.turn_timeout_secs), (1_000, 60));
        assert_eq!(
            (cfg.header_timeout_secs, cfg.shutdown_timeout_secs),
            (5, 20)
        );
        for (flag, value) in [
            ("--max-connections", "0"),
            ("--max-connections", "30001"),
            ("--max-tcp-connections", "1048577"),
            ("--max-rooms", "-1"),
            ("--turn-timeout", "3601"),
            ("--header-timeout", "61"),
            ("--shutdown-timeout", "0"),
            ("--pow-difficulty", "x"),
            ("--db", ""),
        ] {
            assert!(configured(&[flag, value]).is_err(), "{flag} {value}");
        }
        assert!(configured(&["--unknown", "1"]).is_err());
        Ok(())
    }

    #[test]
    fn an_idle_connection_is_pinged_before_it_is_closed() {
        let config = |ping_interval_secs| ServerConfig {
            ping_interval_secs,
            ..named()
        };
        assert!(config(DEFAULT_IDLE_TIMEOUT_SECS - 1).validate().is_ok());
        assert!(config(DEFAULT_IDLE_TIMEOUT_SECS).validate().is_err());
    }

    #[test]
    fn environment_values_are_read_and_checked() -> Result<(), ServerError> {
        let mut cfg = ServerConfig::default();
        settings::apply_env(&mut cfg, |name| {
            (name == "PLAYDQMJ1_MAX_ROOMS").then(|| OsString::from("77"))
        })?;
        assert_eq!(cfg.max_rooms, 77);
        let refused = settings::apply_env(&mut cfg, |name| {
            (name == "PLAYDQMJ1_MAX_ROOMS").then(|| OsString::from("many"))
        });
        assert_eq!(
            refused.map_err(|err| err.to_string()),
            Err("configuration error: invalid value for PLAYDQMJ1_MAX_ROOMS".to_owned())
        );
        Ok(())
    }

    #[test]
    fn a_service_reads_its_name_and_its_retention_from_the_environment() -> Result<(), ServerError>
    {
        let started_with = |days: Option<&str>| {
            let mut cfg = ServerConfig::default();
            settings::apply_env(&mut cfg, |name| match name {
                "PLAYDQMJ1_SERVER_NAME" => Some("play.example.org".into()),
                "PLAYDQMJ1_RETENTION_DAYS" => days.map(OsString::from),
                _ => None,
            })?;
            cfg.validate()?;
            Ok::<_, ServerError>(cfg)
        };
        let defaults = started_with(None)?;
        assert_eq!(defaults.public_name()?.as_str(), "play.example.org");
        assert_eq!(defaults.retention_days, 365);
        for (days, kept) in [("30", 30), ("3650", 3_650)] {
            assert_eq!(started_with(Some(days))?.retention_days, kept);
        }
        for refused in ["29", "3651", "0", "", "-1"] {
            assert!(started_with(Some(refused)).is_err(), "{refused}");
        }
        Ok(())
    }
}
