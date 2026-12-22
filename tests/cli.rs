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
#[test]
fn service_manager_follows_start_watchdog_and_stop() -> TestResult {
    use std::os::unix::net::UnixDatagram;
    use std::time::Duration;

    let dir = std::env::temp_dir().join(format!("playdqmj1-notify-{}", std::process::id()));
    std::fs::create_dir(&dir)?;
    let mut species = vec![0u8; 8 + 136];
    species[..4].copy_from_slice(b"EKT\0");
    species[4] = 1;
    std::fs::write(dir.join("DamageTbl.bin"), vec![0u8; 256 * 8])?;
    std::fs::write(dir.join("TokugiDataTbl.bin"), vec![0u8; 256 * 40])?;
    std::fs::write(dir.join("EnmyKindTbl.bin"), species)?;
    let manager = UnixDatagram::bind(dir.join("notify"))?;
    manager.set_read_timeout(Some(Duration::from_secs(20)))?;
    let state = || -> TestResult<String> {
        let mut buffer = [0u8; 64];
        let len = manager.recv(&mut buffer)?;
        Ok(String::from_utf8(buffer[..len].to_vec())?)
    };
    let mut process = server()
        .args(["--bind", "127.0.0.1:0", "--admin-bind", "127.0.0.1:0"])
        .args(["--db", ":memory:", "--data-dir"])
        .arg(&dir)
        .env("NOTIFY_SOCKET", dir.join("notify"))
        .env("WATCHDOG_USEC", "100000")
        .stdout(std::process::Stdio::null())
        .spawn()?;
    let observed = (|| {
        let started = [state()?, state()?, state()?];
        let stop = Command::new("kill")
            .arg(process.id().to_string())
            .status()?;
        let mut last = state()?;
        while last == "WATCHDOG=1" {
            last = state()?;
        }
        TestResult::Ok((started, stop.success(), last))
    })();
    if observed.is_err() {
        process.kill()?;
    }
    let status = process.wait()?;
    std::fs::remove_dir_all(&dir)?;
    let (started, stopped, last) = observed?;
    assert_eq!(started, ["READY=1", "WATCHDOG=1", "WATCHDOG=1"]);
    assert!(stopped && status.success());
    assert_eq!(last, "STOPPING=1");
    Ok(())
}
