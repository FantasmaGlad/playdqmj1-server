use std::ffi::OsString;
use std::path::PathBuf;
use std::str::FromStr;

use super::{ServerConfig, StorageLocation};
use crate::error::ServerError;

struct Setting {
    flag: &'static str,
    variable: &'static str,
    set: fn(&mut ServerConfig, &str) -> Option<()>,
}

const SETTINGS: [Setting; 16] = [
    Setting {
        flag: "--bind",
        variable: "PLAYDQMJ1_BIND",
        set: |config, raw| parse(&mut config.bind_addr, raw),
    },
    Setting {
        flag: "--admin-bind",
        variable: "PLAYDQMJ1_ADMIN_BIND",
        set: |config, raw| parse(&mut config.admin_bind_addr, raw),
    },
    Setting {
        flag: "--trusted-proxy",
        variable: "PLAYDQMJ1_TRUSTED_PROXY",
        set: |config, raw| raw.parse().ok().map(|ip| config.trusted_proxy = Some(ip)),
    },
    Setting {
        flag: "--db",
        variable: "PLAYDQMJ1_DB_PATH",
        set: |config, raw| path(raw).map(|file| config.storage = storage_location(file)),
    },
    Setting {
        flag: "--data-dir",
        variable: "PLAYDQMJ1_DATA_DIR",
        set: |config, raw| path(raw).map(|dir| config.data_dir = Some(dir)),
    },
    Setting {
        flag: "--pow-difficulty",
        variable: "PLAYDQMJ1_POW_DIFFICULTY",
        set: |config, raw| parse(&mut config.pow_difficulty, raw),
    },
    Setting {
        flag: "--max-connections",
        variable: "PLAYDQMJ1_MAX_CONNECTIONS",
        set: |config, raw| parse(&mut config.max_connections, raw),
    },
    Setting {
        flag: "--max-tcp-connections",
        variable: "PLAYDQMJ1_MAX_TCP_CONNECTIONS",
        set: |config, raw| parse(&mut config.max_tcp_connections, raw),
    },
    Setting {
        flag: "--max-per-ip",
        variable: "PLAYDQMJ1_MAX_PER_IP",
        set: |config, raw| parse(&mut config.max_per_ip, raw),
    },
    Setting {
        flag: "--max-per-key",
        variable: "PLAYDQMJ1_MAX_PER_KEY",
        set: |config, raw| parse(&mut config.max_per_key, raw),
    },
    Setting {
        flag: "--max-rooms",
        variable: "PLAYDQMJ1_MAX_ROOMS",
        set: |config, raw| parse(&mut config.max_rooms, raw),
    },
    Setting {
        flag: "--auth-timeout",
        variable: "PLAYDQMJ1_AUTH_TIMEOUT_SECS",
        set: |config, raw| parse(&mut config.auth_timeout_secs, raw),
    },
    Setting {
        flag: "--turn-timeout",
        variable: "PLAYDQMJ1_TURN_TIMEOUT_SECS",
        set: |config, raw| parse(&mut config.turn_timeout_secs, raw),
    },
    Setting {
        flag: "--send-timeout",
        variable: "PLAYDQMJ1_SEND_TIMEOUT_SECS",
        set: |config, raw| parse(&mut config.send_timeout_secs, raw),
    },
    Setting {
        flag: "--header-timeout",
        variable: "PLAYDQMJ1_HEADER_TIMEOUT_SECS",
        set: |config, raw| parse(&mut config.header_timeout_secs, raw),
    },
    Setting {
        flag: "--shutdown-timeout",
        variable: "PLAYDQMJ1_SHUTDOWN_TIMEOUT_SECS",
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
