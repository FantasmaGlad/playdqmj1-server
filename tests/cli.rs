use std::process::{Command, Output};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn server() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_playdqmj1-server"));
    command.env_clear();
    command
}

fn log(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[cfg(unix)]
#[test]
fn values_outside_utf8_are_refused_by_name() -> TestResult {
    use std::os::unix::ffi::OsStrExt;

    let broken = std::ffi::OsStr::from_bytes(b"/srv/\xFF");
    for name in ["PLAYDQMJ1_DB_PATH", "PLAYDQMJ1_DATA_DIR", "PLAYDQMJ1_BIND"] {
        let output = server().env(name, broken).output()?;
        assert!(!output.status.success());
        assert!(log(&output).contains(&format!("{name} is not valid UTF-8")));
    }
    let output = server().arg("--db").arg(broken).output()?;
    assert!(!output.status.success());
    assert!(log(&output).contains("--db is not valid UTF-8"));
    Ok(())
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
        assert!(revision == "unknown" || revision.len() == 7, "{revision}");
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
