use std::ffi::OsString;
use std::path::PathBuf;
use std::str::FromStr;

use super::{ServerConfig, StorageLocation};
use crate::error::ServerError;

struct Setting {
    flag: &'static str,
    variable: &'static str,
    value: &'static str,
    role: &'static str,
    set: fn(&mut ServerConfig, &str) -> Option<()>,
}

const SETTINGS: [Setting; 16] = [
    Setting {
        flag: "--bind",
        variable: "PLAYDQMJ1_BIND",
        value: "<addr>",
        role: "Public listener for /ws and /api/v1",
        set: |config, raw| parse(&mut config.bind_addr, raw),
    },
    Setting {
        flag: "--admin-bind",
        variable: "PLAYDQMJ1_ADMIN_BIND",
        value: "<addr>",
        role: "Loopback listener for /healthz, /readyz and /metrics",
        set: |config, raw| parse(&mut config.admin_bind_addr, raw),
    },
    Setting {
        flag: "--trusted-proxy",
        variable: "PLAYDQMJ1_TRUSTED_PROXY",
        value: "<ip>",
        role: "Peer allowed to set X-Real-IP",
        set: |config, raw| raw.parse().ok().map(|ip| config.trusted_proxy = Some(ip)),
    },
    Setting {
        flag: "--db",
        variable: "PLAYDQMJ1_DB_PATH",
        value: "<path>",
        role: "SQLite file or :memory:",
        set: |config, raw| path(raw).map(|file| config.storage = storage_location(file)),
    },
    Setting {
        flag: "--data-dir",
        variable: "PLAYDQMJ1_DATA_DIR",
        value: "<dir>",
        role: "Directory of the extracted battle tables, required",
        set: |config, raw| path(raw).map(|dir| config.data_dir = Some(dir)),
    },
    Setting {
        flag: "--pow-difficulty",
        variable: "PLAYDQMJ1_POW_DIFFICULTY",
        value: "<bits>",
        role: "Leading zero bits of the login proof of work",
        set: |config, raw| parse(&mut config.pow_difficulty, raw),
    },
    Setting {
        flag: "--max-connections",
        variable: "PLAYDQMJ1_MAX_CONNECTIONS",
        value: "<count>",
        role: "WebSocket sessions",
        set: |config, raw| parse(&mut config.max_connections, raw),
    },
    Setting {
        flag: "--max-tcp-connections",
        variable: "PLAYDQMJ1_MAX_TCP_CONNECTIONS",
        value: "<count>",
        role: "TCP connections, sessions included",
        set: |config, raw| parse(&mut config.max_tcp_connections, raw),
    },
    Setting {
        flag: "--max-per-ip",
        variable: "PLAYDQMJ1_MAX_PER_IP",
        value: "<count>",
        role: "WebSocket sessions per IPv4 address or IPv6 /64, 16 times as many per /48",
        set: |config, raw| parse(&mut config.max_per_ip, raw),
    },
    Setting {
        flag: "--max-per-key",
        variable: "PLAYDQMJ1_MAX_PER_KEY",
        value: "<count>",
        role: "WebSocket sessions per player key",
        set: |config, raw| parse(&mut config.max_per_key, raw),
    },
    Setting {
        flag: "--max-rooms",
        variable: "PLAYDQMJ1_MAX_ROOMS",
        value: "<count>",
        role: "Waiting rooms and active matches",
        set: |config, raw| parse(&mut config.max_rooms, raw),
    },
    Setting {
        flag: "--auth-timeout",
        variable: "PLAYDQMJ1_AUTH_TIMEOUT_SECS",
        value: "<secs>",
        role: "Delay to answer the login challenge",
        set: |config, raw| parse(&mut config.auth_timeout_secs, raw),
    },
    Setting {
        flag: "--turn-timeout",
        variable: "PLAYDQMJ1_TURN_TIMEOUT_SECS",
        value: "<secs>",
        role: "Delay to submit the orders of a turn",
        set: |config, raw| parse(&mut config.turn_timeout_secs, raw),
    },
    Setting {
        flag: "--send-timeout",
        variable: "PLAYDQMJ1_SEND_TIMEOUT_SECS",
        value: "<secs>",
        role: "Delay without progress before a response or a frame is cut",
        set: |config, raw| parse(&mut config.send_timeout_secs, raw),
    },
    Setting {
        flag: "--header-timeout",
        variable: "PLAYDQMJ1_HEADER_TIMEOUT_SECS",
        value: "<secs>",
        role: "Delay to receive a request header, idle time included",
        set: |config, raw| parse(&mut config.header_timeout_secs, raw),
    },
    Setting {
        flag: "--shutdown-timeout",
        variable: "PLAYDQMJ1_SHUTDOWN_TIMEOUT_SECS",
        value: "<secs>",
        role: "Delay for open connections on shutdown",
        set: |config, raw| parse(&mut config.shutdown_timeout_secs, raw),
    },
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
        (self.set)(config, &value)
            .ok_or_else(|| ServerError::Config(format!("invalid value for {name}")))
    }
}

pub(super) fn usage() -> String {
    let line = |option: &str, role: &str| format!("  {option:<30} {role}");
    let mut lines = vec![
        "Usage: playdqmj1-server [OPTIONS]".to_owned(),
        String::new(),
        "Options:".to_owned(),
    ];
    lines.extend(SETTINGS.iter().map(|setting| {
        let role = format!("{} [env: {}]", setting.role, setting.variable);
        line(&format!("{} {}", setting.flag, setting.value), &role)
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
    for setting in &SETTINGS {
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
