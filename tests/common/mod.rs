#![allow(
    dead_code,
    reason = "each test crate uses a different subset of these helpers"
)]

pub mod client;
pub mod tables;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

use playdqmj1_core::proto::{ClientMessage, OrderList, SEED_LEN, ServerName, SubmitOrders, Team};
use playdqmj1_core::sim::{
    ActionKind, BattleOrder, FighterStats, Inventory, MonsterOrigin, SkillGroup, TeamMember, Traits,
};
use playdqmj1_server::rules::TABLE_FILES;
use playdqmj1_server::{LoadedRules, ServerConfig, ServerInstance, StorageLocation};
use rusqlite::OptionalExtension;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

pub type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub const SERVER_NAME: &str = "play.example.test:8443";
pub const PATIENCE: Duration = Duration::from_secs(5);
pub const STURDY: [u16; 4] = [500, 10, 400, 50];
pub const STRONG: [u16; 4] = [500, 400, 400, 400];
pub const FRAGILE: [u16; 4] = [1, 10, 10, 10];

pub fn rules() -> TestResult<LoadedRules> {
    Ok(LoadedRules::from_files(tables::synthetic())?)
}

pub fn member([max_hp, attack, defense, agility]: [u16; 4]) -> TeamMember {
    let mut skill_groups = [SkillGroup::default(); 3];
    skill_groups[0] = SkillGroup {
        group: 1,
        points: 100,
    };
    TeamMember {
        origin: MonsterOrigin {
            species_id: 1,
            level: 20,
            synthesis: 0,
            skill_groups,
        },
        weapon: 0,
        traits: Traits::default(),
        stats: FighterStats {
            max_hp,
            max_mp: tables::FIREBALL_COST,
            attack,
            defense,
            agility,
            wisdom: 80,
        },
    }
}

pub fn team(stats: [u16; 4]) -> TestResult<Team> {
    Ok(Team::new(&[member(stats)], Inventory::default())?)
}

pub const fn order(actor: u8, target: u8, kind: ActionKind) -> BattleOrder {
    BattleOrder {
        actor,
        target,
        kind,
    }
}

pub fn submit(match_id: u64, turn: u16, orders: &[BattleOrder]) -> TestResult<ClientMessage> {
    Ok(ClientMessage::SubmitOrders(SubmitOrders {
        match_id,
        turn,
        orders: OrderList::new(orders)?,
    }))
}

pub fn attack(match_id: u64, turn: u16, side: u8) -> TestResult<ClientMessage> {
    let (actor, target) = if side == 0 { (0, 4) } else { (4, 0) };
    submit(match_id, turn, &[order(actor, target, ActionKind::Attack)])
}

pub fn test_config() -> ServerConfig {
    ServerConfig {
        server_name: ServerName::parse(SERVER_NAME).ok(),
        admin_bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        storage: StorageLocation::InMemory,
        pow_difficulty: 4,
        db_batch_ms: 10,
        drain_timeout_secs: 0,
        ..ServerConfig::default()
    }
}

pub async fn start(change: impl FnOnce(&mut ServerConfig)) -> TestResult<ServerInstance> {
    let mut config = test_config();
    change(&mut config);
    Ok(ServerInstance::start(config, rules()?).await?)
}

pub async fn wait_until(reached: impl Fn() -> bool) -> TestResult {
    timeout(PATIENCE, async {
        while !reached() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await?;
    Ok(())
}

pub async fn metrics(admin: SocketAddr) -> TestResult<String> {
    let mut tcp = TcpStream::connect(admin).await?;
    tcp.write_all(b"GET /metrics HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await?;
    let mut page = String::new();
    timeout(PATIENCE, tcp.read_to_string(&mut page)).await??;
    Ok(page)
}

pub async fn metric(admin: SocketAddr, name: &str) -> TestResult<u64> {
    let page = metrics(admin).await?;
    let value = page
        .lines()
        .find_map(|line| line.strip_prefix(name)?.strip_prefix(' '))
        .ok_or_else(|| format!("no metric {name}"))?;
    Ok(value.parse()?)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoredSeed {
    pub seed: [u8; SEED_LEN],
    pub wait_s: i64,
    pub withheld: bool,
}

impl StoredSeed {
    pub fn waits_a_day(&self) -> bool {
        !self.withheld && (86_390..=86_401).contains(&self.wait_s)
    }
}

pub struct Folder(PathBuf);

impl Folder {
    pub fn new() -> TestResult<Self> {
        let mut nonce = [0u8; 8];
        playdqmj1_server::auth::fill_random_bytes(&mut nonce)?;
        let name = format!("playdqmj1-test-{:016x}", u64::from_le_bytes(nonce));
        let path = std::env::temp_dir().join(name);
        std::fs::create_dir(&path)?;
        Ok(Self(path))
    }

    pub fn path(&self) -> &std::path::Path {
        &self.0
    }

    pub fn database(&self) -> PathBuf {
        self.0.join("state.sqlite3")
    }

    pub fn write_tables(&self) -> TestResult {
        for (name, bytes) in TABLE_FILES.iter().zip(tables::synthetic()) {
            std::fs::write(self.0.join(name), bytes)?;
        }
        Ok(())
    }

    pub fn record_days(&self, days: u32, newest_s: u64) -> TestResult {
        let database = rusqlite::Connection::open(self.database())?;
        database.busy_timeout(PATIENCE)?;
        database.execute(
            "WITH RECURSIVE ago(days) AS (SELECT ?1 UNION ALL SELECT days - 1 FROM ago WHERE days > 0)
             INSERT INTO recorded_days (seen_at_s) SELECT ?2 - days * 86400 FROM ago",
            rusqlite::params![days, i64::try_from(newest_s)?],
        )?;
        Ok(())
    }

    pub fn seed_of(&self, match_id: u64) -> TestResult<Option<StoredSeed>> {
        let database = rusqlite::Connection::open(self.database())?;
        database.busy_timeout(PATIENCE)?;
        let stored = database.query_row(
            "SELECT seed, public_from_s - unixepoch(), withheld FROM match_seeds
             WHERE match_id = ?1",
            [i64::try_from(match_id)?],
            |row| {
                Ok(StoredSeed {
                    seed: row.get(0)?,
                    wait_s: row.get(1)?,
                    withheld: row.get(2)?,
                })
            },
        );
        Ok(stored.optional()?)
    }

    pub fn delay_seed(&self, match_id: u64, wait_s: i64) -> TestResult {
        let database = rusqlite::Connection::open(self.database())?;
        database.busy_timeout(PATIENCE)?;
        database.execute(
            "UPDATE match_seeds SET public_from_s = unixepoch() + ?2 WHERE match_id = ?1",
            [i64::try_from(match_id)?, wait_s],
        )?;
        Ok(())
    }

    pub fn lock_database(&self) -> TestResult<rusqlite::Connection> {
        let external = rusqlite::Connection::open(self.database())?;
        external.execute_batch("BEGIN IMMEDIATE")?;
        Ok(external)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        if let Err(err) = std::fs::remove_dir_all(&self.0) {
            eprintln!("temporary folder left behind: {err}");
        }
    }
}
