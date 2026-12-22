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
