use std::process::Command;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn server() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_playdqmj1-server"));
    command.env_clear();
    command
}

#[cfg(unix)]
#[test]
fn values_outside_utf8_are_refused_by_name() -> TestResult {
    use std::os::unix::ffi::OsStrExt;

    let refused = |command: &mut Command, name: &str| -> TestResult {
        let output = command.output()?;
        assert!(!output.status.success());
        let log = String::from_utf8(output.stdout)?;
        assert!(log.contains(&format!("{name} is not valid UTF-8")), "{log}");
        Ok(())
    };
    let broken = std::ffi::OsStr::from_bytes(b"/srv/\xFF");
    for name in ["PLAYDQMJ1_DB_PATH", "PLAYDQMJ1_DATA_DIR", "PLAYDQMJ1_BIND"] {
        refused(server().env(name, broken), name)?;
    }
    refused(server().arg("--db").arg(broken), "--db")
}

#[test]
fn help_and_version_need_no_configuration() -> TestResult {
    for flag in ["--version", "-V"] {
        let output = server()
            .env("PLAYDQMJ1_BIND", "invalid")
            .arg(flag)
            .output()?;
        assert!(output.status.success());
        let text = String::from_utf8(output.stdout)?;
        let expected = concat!("playdqmj1-server ", env!("CARGO_PKG_VERSION"), "+");
        let revision = text.trim().strip_prefix(expected).ok_or("version")?;
        let commit = revision.strip_suffix("-modified").unwrap_or(revision);
        assert!(commit == "unknown" || commit.len() >= 7, "{revision}");
    }
    for args in [vec!["--help"], vec!["--db", "file", "-h"]] {
        let output = server().args(args).output()?;
        assert!(output.status.success());
        let text = String::from_utf8(output.stdout)?;
        for option in ["--bind <addr>", "--max-rooms <count>", "PLAYDQMJ1_DB_PATH"] {
            assert!(text.contains(option), "{option}");
        }
    }
    let output = server().args(["--db", "--help"]).output()?;
    assert!(!output.status.success());
    Ok(())
}

#[cfg(target_os = "linux")]
mod service_manager {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpStream;
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::net::{SocketAddr, UnixDatagram};
    use std::path::PathBuf;
    use std::process::{Child, Stdio};
    use std::time::Duration;

    use super::*;

    const PERIODS_TO_STALL: usize = 10;

    struct Manager {
        socket: UnixDatagram,
        name: String,
        tables: PathBuf,
    }

    impl Manager {
        fn new() -> TestResult<Self> {
            let mut nonce = [0u8; 8];
            playdqmj1_server::auth::fill_random_bytes(&mut nonce)?;
            let name = format!("playdqmj1-manager-{:016x}", u64::from_le_bytes(nonce));
            let socket = UnixDatagram::bind_addr(&SocketAddr::from_abstract_name(&name)?)?;
            socket.set_read_timeout(Some(Duration::from_secs(20)))?;
            let tables = std::env::temp_dir().join(&name);
            std::fs::create_dir(&tables)?;
            let mut species = vec![0u8; 8 + 136];
            species[..4].copy_from_slice(b"EKT\0");
            species[4] = 1;
            std::fs::write(tables.join("DamageTbl.bin"), vec![0u8; 256 * 8])?;
            std::fs::write(tables.join("TokugiDataTbl.bin"), vec![0u8; 256 * 40])?;
            std::fs::write(tables.join("EnmyKindTbl.bin"), species)?;
            Ok(Self {
                socket,
                name,
                tables,
            })
        }

        fn spawn(&self) -> TestResult<Child> {
            Ok(server()
                .args(["--bind", "127.0.0.1:0", "--admin-bind", "127.0.0.1:0"])
                .args(["--db", ":memory:", "--data-dir"])
                .arg(&self.tables)
                .env("NOTIFY_SOCKET", format!("@{}", self.name))
                .env("WATCHDOG_USEC", "100000")
                .stdout(Stdio::piped())
                .spawn()?)
        }

        fn state(&self) -> TestResult<String> {
            let mut buffer = [0u8; 64];
            let len = self.socket.recv(&mut buffer)?;
            Ok(String::from_utf8(buffer[..len].to_vec())?)
        }

        fn follow(&self, process: &Child, log: &mut impl BufRead) -> TestResult {
            let address = listening_address(log)?;
            for expected in ["READY=1", "WATCHDOG=1", "WATCHDOG=1"] {
                assert_eq!(self.state()?, expected);
            }
            let mut reader = TcpStream::connect(address)?;
            let request = "GET /api/v1/openapi.json HTTP/1.1\r\nHost: localhost\r\n\r\n";
            reader.write_all(request.repeat(100).as_bytes())?;
            reader.read_exact(&mut [0u8; 1])?;
            for _ in 0..PERIODS_TO_STALL {
                assert_eq!(self.state()?, "WATCHDOG=1");
            }
            let id = process.id().to_string();
            assert!(Command::new("kill").arg(id).status()?.success());
            while self.state()? != "STOPPING=1" {}
            for _ in 0..3 {
                assert_eq!(self.state()?, "WATCHDOG=1");
            }
            drop(reader);
            Ok(())
        }
    }

    fn listening_address(log: &mut impl BufRead) -> TestResult<String> {
        for line in log.lines() {
            let entry: serde_json::Value = serde_json::from_str(&line?)?;
            if let Some(address) = entry["fields"]["addr"].as_str() {
                return Ok(address.to_owned());
            }
        }
        Err("the server never listened".into())
    }

    impl Drop for Manager {
        fn drop(&mut self) {
            if let Err(err) = std::fs::remove_dir_all(&self.tables) {
                eprintln!("temporary tables left behind: {err}");
            }
        }
    }

    #[test]
    fn states_follow_the_start_the_watchdog_and_a_slow_stop() -> TestResult {
        let manager = Manager::new()?;
        let mut process = manager.spawn()?;
        let mut log = BufReader::new(process.stdout.take().ok_or("stdout")?);
        let followed = manager.follow(&process, &mut log);
        if followed.is_err() {
            process.kill()?;
        }
        let status = process.wait()?;
        followed?;
        assert!(status.success());
        Ok(())
    }
}
