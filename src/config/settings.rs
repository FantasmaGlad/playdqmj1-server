use std::ffi::OsString;
use std::path::PathBuf;
use std::str::FromStr;

use playdqmj1_core::proto::{MAX_POW_DIFFICULTY, ServerName};

use super::{ServerConfig, StorageLocation};
use crate::error::ServerError;

const PROCESS_DESCRIPTORS: u64 = 1_048_576;
const SQLITE_MAX_PAGES: u64 = 4_294_967_294;
const MIN_PAGES: u64 = 64;
const MAX_FRAMES: u64 = 1_000_000;
const MAX_WAITING_FRAMES: u64 = 4_096;

struct Setting {
    flag: &'static str,
    variable: &'static str,
    value: &'static str,
    role: &'static str,
    kind: Kind,
}

enum Kind {
    Text {
        get: fn(&ServerConfig) -> Option<String>,
        set: fn(&mut ServerConfig, &str) -> Option<()>,
    },
    Number(Number),
}

struct Number {
    field: &'static str,
    min: u64,
    max: u64,
    get: fn(&ServerConfig) -> u64,
    set: fn(&mut ServerConfig, u64) -> Option<()>,
}

macro_rules! number {
    ($field:ident, $min:expr, $max:expr) => {
        Number {
            field: stringify!($field),
            min: $min,
            max: $max,
            get: |config| u64::try_from(config.$field).unwrap_or(u64::MAX),
            set: |config, value| {
                config.$field = value.try_into().ok()?;
                Some(())
            },
        }
    };
}

static SETTINGS: &[Setting] = &[
    Setting {
        flag: "--server-name",
        variable: "PLAYDQMJ1_SERVER_NAME",
        value: "<host[:port]>",
        role: "Public name of the server in lowercase, signed by its players, required",
        kind: Kind::Text {
            get: |config| Some(config.server_name?.as_str().to_owned()),
            set: |config, raw| {
                config.server_name = Some(ServerName::parse(raw).ok()?);
                Some(())
            },
        },
    },
    Setting {
        flag: "--bind",
        variable: "PLAYDQMJ1_BIND",
        value: "<addr>",
        role: "Public listener for /ws and /api/v1",
        kind: Kind::Text {
            get: |config| Some(config.bind_addr.to_string()),
            set: |config, raw| parse(&mut config.bind_addr, raw),
        },
    },
    Setting {
        flag: "--admin-bind",
        variable: "PLAYDQMJ1_ADMIN_BIND",
        value: "<addr>",
        role: "Loopback listener for /healthz, /readyz and /metrics",
        kind: Kind::Text {
            get: |config| Some(config.admin_bind_addr.to_string()),
            set: |config, raw| parse(&mut config.admin_bind_addr, raw),
        },
    },
    Setting {
        flag: "--trusted-proxy",
        variable: "PLAYDQMJ1_TRUSTED_PROXY",
        value: "<ip>",
        role: "Peer allowed to set X-Real-IP",
        kind: Kind::Text {
            get: |config| config.trusted_proxy.map(|ip| ip.to_string()),
            set: |config, raw| raw.parse().ok().map(|ip| config.trusted_proxy = Some(ip)),
        },
    },
    Setting {
        flag: "--db",
        variable: "PLAYDQMJ1_DB_PATH",
        value: "<path>",
        role: "SQLite file or :memory:",
        kind: Kind::Text {
            get: |config| match &config.storage {
                StorageLocation::File(file) => Some(file.display().to_string()),
                StorageLocation::InMemory => Some(":memory:".to_owned()),
            },
            set: |config, raw| path(raw).map(|file| config.storage = storage_location(file)),
        },
    },
    Setting {
        flag: "--data-dir",
        variable: "PLAYDQMJ1_DATA_DIR",
        value: "<dir>",
        role: "Directory of the extracted battle tables, required",
        kind: Kind::Text {
            get: |config| Some(config.data_dir.as_ref()?.display().to_string()),
            set: |config, raw| path(raw).map(|dir| config.data_dir = Some(dir)),
        },
    },
    Setting {
        flag: "--pow-difficulty",
        variable: "PLAYDQMJ1_POW_DIFFICULTY",
        value: "<bits>",
        role: "Leading zero bits of the login proof of work",
        kind: Kind::Number(number!(pow_difficulty, 0, MAX_POW_DIFFICULTY as u64)),
    },
    Setting {
        flag: "--max-connections",
        variable: "PLAYDQMJ1_MAX_CONNECTIONS",
        value: "<count>",
        role: "WebSocket sessions, at most the TCP connections",
        kind: Kind::Number(number!(max_connections, 1, PROCESS_DESCRIPTORS)),
    },
    Setting {
        flag: "--max-tcp-connections",
        variable: "PLAYDQMJ1_MAX_TCP_CONNECTIONS",
        value: "<count>",
        role: "TCP connections, sessions included",
        kind: Kind::Number(number!(max_tcp_connections, 1, PROCESS_DESCRIPTORS)),
    },
    Setting {
        flag: "--max-per-ip",
        variable: "PLAYDQMJ1_MAX_PER_IP",
        value: "<count>",
        role: "WebSocket sessions per IPv4 address or IPv6 /64, 16 times as many per /48",
        kind: Kind::Number(number!(max_per_ip, 1, PROCESS_DESCRIPTORS)),
    },
    Setting {
        flag: "--max-per-key",
        variable: "PLAYDQMJ1_MAX_PER_KEY",
        value: "<count>",
        role: "WebSocket sessions per player key",
        kind: Kind::Number(number!(max_per_key, 1, PROCESS_DESCRIPTORS)),
    },
    Setting {
        flag: "--max-rooms",
        variable: "PLAYDQMJ1_MAX_ROOMS",
        value: "<count>",
        role: "Private rooms waiting for an opponent",
        kind: Kind::Number(number!(max_rooms, 1, PROCESS_DESCRIPTORS)),
    },
    Setting {
        flag: "--max-matches",
        variable: "PLAYDQMJ1_MAX_MATCHES",
        value: "<count>",
        role: "Matches being played",
        kind: Kind::Number(number!(max_matches, 1, PROCESS_DESCRIPTORS)),
    },
    Setting {
        flag: "--auth-timeout",
        variable: "PLAYDQMJ1_AUTH_TIMEOUT_SECS",
        value: "<secs>",
        role: "Delay to answer the login challenge",
        kind: Kind::Number(number!(auth_timeout_secs, 1, 300)),
    },
    Setting {
        flag: "--turn-timeout",
        variable: "PLAYDQMJ1_TURN_TIMEOUT_SECS",
        value: "<secs>",
        role: "Delay to submit the orders of a turn",
        kind: Kind::Number(number!(turn_timeout_secs, 1, 3_600)),
    },
    Setting {
        flag: "--resume-timeout",
        variable: "PLAYDQMJ1_RESUME_TIMEOUT_SECS",
        value: "<secs>",
        role: "Delay to return to a match after a disconnection",
        kind: Kind::Number(number!(resume_timeout_secs, 0, 600)),
    },
    Setting {
        flag: "--room-timeout",
        variable: "PLAYDQMJ1_ROOM_TIMEOUT_SECS",
        value: "<secs>",
        role: "Delay before a room without an opponent is closed",
        kind: Kind::Number(number!(room_timeout_secs, 1, 86_400)),
    },
    Setting {
        flag: "--send-timeout",
        variable: "PLAYDQMJ1_SEND_TIMEOUT_SECS",
        value: "<secs>",
        role: "Delay without progress before a response or a frame is cut",
        kind: Kind::Number(number!(send_timeout_secs, 1, 300)),
    },
    Setting {
        flag: "--header-timeout",
        variable: "PLAYDQMJ1_HEADER_TIMEOUT_SECS",
        value: "<secs>",
        role: "Delay to receive a request header, idle time included",
        kind: Kind::Number(number!(header_timeout_secs, 1, 60)),
    },
    Setting {
        flag: "--drain-timeout",
        variable: "PLAYDQMJ1_DRAIN_TIMEOUT_SECS",
        value: "<secs>",
        role: "Delay for running matches to end on shutdown, before they are cancelled; keep it below TimeoutStopSec of the systemd unit",
        kind: Kind::Number(number!(drain_timeout_secs, 0, 3_600)),
    },
    Setting {
        flag: "--shutdown-timeout",
        variable: "PLAYDQMJ1_SHUTDOWN_TIMEOUT_SECS",
        value: "<secs>",
        role: "Delay for open connections on shutdown",
        kind: Kind::Number(number!(shutdown_timeout_secs, 1, 60)),
    },
    Setting {
        flag: "--retention-days",
        variable: "PLAYDQMJ1_RETENTION_DAYS",
        value: "<days>",
        role: "Days without a login after which a player is erased with its ratings",
        kind: Kind::Number(number!(retention_days, 30, 3_650)),
    },
];

static FIXED: &[Number] = &[
    number!(max_spectators_per_room, 0, PROCESS_DESCRIPTORS),
    number!(rematch_timeout_secs, 1, 600),
    number!(ping_interval_secs, 1, 300),
    number!(idle_timeout_secs, 2, 600),
    number!(max_frames_per_sec, 1, MAX_FRAMES),
    number!(frame_burst, 1, MAX_FRAMES),
    number!(db_max_page_count, MIN_PAGES, SQLITE_MAX_PAGES),
    number!(db_batch_ms, 1, 10_000),
    number!(db_recovery_ms, 1, 3_600_000),
    number!(db_queue_capacity, 1, PROCESS_DESCRIPTORS),
    number!(outbound_queue_capacity, 1, MAX_WAITING_FRAMES),
];

fn parse<T: FromStr>(target: &mut T, raw: &str) -> Option<()> {
    *target = raw.parse().ok()?;
    Some(())
}

fn path(raw: &str) -> Option<PathBuf> {
    (!raw.is_empty()).then(|| PathBuf::from(raw))
}

fn storage_location(file: PathBuf) -> StorageLocation {
    if file.as_os_str() == ":memory:" {
        StorageLocation::InMemory
    } else {
        StorageLocation::File(file)
    }
}

impl Number {
    fn check(&self, config: &ServerConfig) -> Result<(), ServerError> {
        let value = (self.get)(config);
        if (self.min..=self.max).contains(&value) {
            return Ok(());
        }
        Err(ServerError::Config(format!(
            "{} must be between {} and {}, got {value}",
            self.field, self.min, self.max
        )))
    }
}

impl Setting {
    fn apply(
        &self,
        config: &mut ServerConfig,
        name: &str,
        raw: OsString,
    ) -> Result<(), ServerError> {
        let value = raw
            .into_string()
            .map_err(|_| ServerError::Config(format!("{name} is not valid UTF-8")))?;
        let applied = match &self.kind {
            Kind::Text { set, .. } => set(config, &value),
            Kind::Number(number) => value.parse().ok().and_then(|n| (number.set)(config, n)),
        };
        applied.ok_or_else(|| ServerError::Config(format!("invalid value for {name}")))
    }

    fn describe(&self, defaults: &ServerConfig) -> String {
        let accepted = match &self.kind {
            Kind::Text { get, .. } => get(defaults).map(|text| format!("default: {text}, ")),
            Kind::Number(number) => Some(format!(
                "default: {}, {} to {}, ",
                (number.get)(defaults),
                number.min,
                number.max
            )),
        };
        let accepted = accepted.unwrap_or_default();
        format!("{} [{accepted}env: {}]", self.role, self.variable)
    }
}

fn numbers() -> impl Iterator<Item = &'static Number> {
    let settable = SETTINGS.iter().filter_map(|setting| match &setting.kind {
        Kind::Text { .. } => None,
        Kind::Number(number) => Some(number),
    });
    settable.chain(FIXED)
}

pub(super) fn check_bounds(config: &ServerConfig) -> Result<(), ServerError> {
    numbers().try_for_each(|number| number.check(config))
}

pub(super) fn usage() -> String {
    let defaults = ServerConfig::default();
    let line = |option: &str, role: &str| format!("  {option:<30} {role}");
    let mut lines = vec![
        "Usage: playdqmj1-server [OPTIONS]".to_owned(),
        String::new(),
        "Options:".to_owned(),
    ];
    lines.extend(SETTINGS.iter().map(|setting| {
        let option = format!("{} {}", setting.flag, setting.value);
        line(&option, &setting.describe(&defaults))
    }));
    lines.push(line("--help", "Print this help"));
    lines.push(line(
        "--version",
        "Print the version and the source revision",
    ));
    lines.join("\n")
}

pub(super) fn apply_env(
    config: &mut ServerConfig,
    read: impl Fn(&str) -> Option<OsString>,
) -> Result<(), ServerError> {
    for setting in SETTINGS {
        if let Some(raw) = read(setting.variable) {
            setting.apply(config, setting.variable, raw)?;
        }
    }
    Ok(())
}

pub(super) fn apply_args(
    config: &mut ServerConfig,
    args: impl IntoIterator<Item = OsString>,
) -> Result<(), ServerError> {
    let mut args = args.into_iter();
    while let Some(argument) = args.next() {
        let Some(setting) = SETTINGS.iter().find(|setting| argument == setting.flag) else {
            return Err(ServerError::Config(format!(
                "unknown argument: {}",
                argument.display()
            )));
        };
        let raw = args
            .next()
            .ok_or_else(|| ServerError::Config(format!("missing value for {}", setting.flag)))?;
        setting.apply(config, setting.flag, raw)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::net::limits::SITE_SHARE;

    #[test]
    fn every_number_of_the_configuration_is_bounded() {
        let defaults = ServerConfig::default();
        let debug = format!("{defaults:?}");
        let fields: BTreeMap<&str, u64> = debug
            .split(", ")
            .filter_map(|field| {
                let (name, value) = field.split_once(": ")?;
                Some((name, value.trim_end_matches(" }").parse().ok()?))
            })
            .collect();
        let bounded: BTreeMap<&str, u64> = numbers()
            .map(|number| (number.field, (number.get)(&defaults)))
            .collect();
        assert_eq!(bounded, fields);
        assert!(check_bounds(&defaults).is_ok());
    }

    #[test]
    fn values_outside_the_bounds_are_refused() {
        for number in numbers() {
            for value in [number.min, number.max] {
                let mut config = ServerConfig::default();
                assert!((number.set)(&mut config, value).is_some());
                assert!(number.check(&config).is_ok(), "{} {value}", number.field);
            }
            let outside = [number.min.checked_sub(1), number.max.checked_add(1)];
            for value in outside.into_iter().flatten() {
                let mut config = ServerConfig::default();
                let refused =
                    (number.set)(&mut config, value).is_none() || check_bounds(&config).is_err();
                assert!(refused, "{} {value}", number.field);
            }
        }
    }

    #[test]
    fn the_help_shows_the_default_and_the_bounds_of_each_setting() {
        let usage = usage();
        for (flag, shown) in [
            ("--bind", "[default: 127.0.0.1:8080, env: PLAYDQMJ1_BIND]"),
            ("--server-name", "required [env: PLAYDQMJ1_SERVER_NAME]"),
            ("--trusted-proxy", "[env: PLAYDQMJ1_TRUSTED_PROXY]"),
            (
                "--db",
                "[default: playdqmj1.sqlite3, env: PLAYDQMJ1_DB_PATH]",
            ),
            (
                "--pow-difficulty",
                "[default: 12, 0 to 32, env: PLAYDQMJ1_POW_DIFFICULTY]",
            ),
            (
                "--max-rooms",
                "[default: 8192, 1 to 1048576, env: PLAYDQMJ1_MAX_ROOMS]",
            ),
            (
                "--shutdown-timeout",
                "[default: 10, 1 to 60, env: PLAYDQMJ1_SHUTDOWN_TIMEOUT_SECS]",
            ),
        ] {
            let line = usage
                .lines()
                .find(|line| line.trim_start().starts_with(&format!("{flag} ")))
                .unwrap_or_default();
            assert!(line.ends_with(shown), "{flag}: {line}");
        }
        assert!(usage.contains(&format!("{SITE_SHARE} times as many per /48")));
    }
}
