#![cfg(target_os = "linux")]

mod common;

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use common::client::Client;
use common::{Folder, TestResult};
use playdqmj1_server::rules::TABLE_FILES;

const PLAYERS: u16 = 400;
const KIB_PER_PLAYER: u64 = 16;

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        if let Err(err) = self.0.kill().and_then(|()| self.0.wait()) {
            eprintln!("server left running: {err}");
        }
    }
}

impl Server {
    fn start(folder: &Folder) -> TestResult<(Self, std::net::SocketAddr)> {
        for (name, bytes) in TABLE_FILES.iter().zip(common::tables::synthetic()) {
            std::fs::write(folder.path().join(name), bytes)?;
        }
        let mut process = Command::new(env!("CARGO_BIN_EXE_playdqmj1-server"))
            .env_clear()
            .args(["--server-name", common::SERVER_NAME])
            .args(["--bind", "127.0.0.1:0", "--admin-bind", "127.0.0.1:0"])
            .args(["--max-per-ip", "1000", "--pow-difficulty", "0"])
            .args(["--db", ":memory:", "--data-dir"])
            .arg(folder.path())
            .stdout(Stdio::piped())
            .spawn()?;
        let log = process.stdout.take().ok_or("stdout")?;
        let server = Self(process);
        let mut line = String::new();
        BufReader::new(log).read_line(&mut line)?;
        let entry: serde_json::Value = serde_json::from_str(&line)?;
        let address = entry["fields"]["addr"].as_str().ok_or("address")?;
        Ok((server, address.parse()?))
    }

    fn resident_kib(&self) -> TestResult<u64> {
        let status = std::fs::read_to_string(format!("/proc/{}/status", self.0.id()))?;
        let resident = status
            .lines()
            .find_map(|line| line.strip_prefix("VmRSS:")?.strip_suffix("kB"));
        Ok(resident.ok_or("VmRSS")?.trim().parse()?)
    }
}

#[tokio::test]
async fn a_player_at_rest_costs_at_most_sixteen_kib() -> TestResult {
    let folder = Folder::new()?;
    let (server, address) = Server::start(&folder)?;
    let before = server.resident_kib()?;
    let mut players = Vec::new();
    for index in 0..PLAYERS {
        let mut seed = [7; 32];
        seed[..2].copy_from_slice(&index.to_le_bytes());
        players.push(Client::connect_with(address, seed, "Idle").await?);
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let grown = server.resident_kib()?.saturating_sub(before);
    println!("{grown} KiB for {PLAYERS} players");
    assert!(grown <= KIB_PER_PLAYER * u64::from(PLAYERS), "{grown} KiB");
    drop(players);
    Ok(())
}
