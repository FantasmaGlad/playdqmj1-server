mod common;

use std::io;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use common::{Folder, TestResult, start, wait_until};
use playdqmj1_server::StorageLocation;
use playdqmj1_server::storage::MatchOrigin;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

#[derive(Clone, Default)]
struct Journal(Arc<Mutex<Vec<u8>>>);

impl io::Write for Journal {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut journal = self.0.lock().map_err(|_| io::ErrorKind::Other)?;
        journal.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Journal {
    fn lines_with(&self, words: &str) -> usize {
        self.0.lock().map_or(0, |bytes| {
            let text = String::from_utf8_lossy(&bytes);
            text.lines().filter(|line| line.contains(words)).count()
        })
    }
}

#[tokio::test]
async fn the_journal_tells_a_lost_key_and_never_a_hidden_seed() -> TestResult {
    let journal = Journal::default();
    let written = journal.clone();
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || written.clone())
        .init();
    let folder = Folder::new()?;
    let open = || {
        let storage = StorageLocation::File(folder.database());
        start(|config| {
            config.storage = storage;
            config.db_recovery_ms = 5;
        })
    };
    open().await?.shutdown().await?;
    let database = rusqlite::Connection::open(folder.database())?;
    database.execute_batch(
        "CREATE TRIGGER refuse BEFORE INSERT ON seed_keys
         BEGIN SELECT RAISE(ABORT, 'refused'); END;",
    )?;
    let server = open().await?;
    wait_until(|| journal.lines_with("seed keys refused again") > 2).await?;
    assert_eq!(journal.lines_with("ERROR"), 1);
    assert_eq!(journal.lines_with("lose their proof"), 1);
    assert_eq!(journal.lines_with("seed keys written at last"), 0);
    let keys = server.storage().seed_keys();
    let (first, _) = keys.start_match(MatchOrigin::Queue, Instant::now())?;
    server.shutdown().await?;
    assert_eq!(journal.lines_with("ERROR"), 2);
    assert_eq!(journal.lines_with("have no proof"), 1);
    assert_eq!(journal.lines_with(&format!("from=[{first}")), 2);

    let server = open().await?;
    database.execute_batch("DROP TRIGGER refuse")?;
    wait_until(|| journal.lines_with("seed keys written at last") == 1).await?;
    let keys = server.storage().seed_keys();
    let (match_id, seed) = keys.start_match(MatchOrigin::Room, Instant::now())?;
    let mut tcp = TcpStream::connect(server.local_addr()).await?;
    let path = format!("/api/v1/matches/{match_id}/seed");
    let request = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
    tcp.write_all(request.as_bytes()).await?;
    let mut answer = String::new();
    tcp.read_to_string(&mut answer).await?;
    assert!(answer.starts_with("HTTP/1.1 404"));
    server.shutdown().await?;
    assert_eq!(journal.lines_with("have no proof"), 1);
    assert_eq!(journal.lines_with(&match_id.to_string()), 0);
    assert_eq!(journal.lines_with("SeedKey {"), 0);
    let listed = format!("{seed:02x?}");
    let joined = listed.replace(['[', ']', ',', ' '], "");
    for told in [format!("{seed:?}"), listed, joined] {
        assert_eq!(journal.lines_with(&told), 0);
    }
    Ok(())
}
