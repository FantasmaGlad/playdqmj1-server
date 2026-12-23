use playdqmj1_core::proto::{COMMITMENT_LEN, verify_seed};

use super::*;
use crate::pvp::hub::rematch::MAX_SERIES;

const SEED_PUBLISHED: u8 = 0xCF;

type Exit = fn(&Table);

struct Table {
    bench: Bench,
    now: Moment,
    host: Peer,
    guest: Peer,
    witness: Peer,
    played: Vec<(u64, [u8; COMMITMENT_LEN])>,
}

impl Table {
    fn open(bench: Bench) -> TestResult<Self> {
        let now = Moment::now();
        let (host, guest, code, started) = bench.private_match(now)?;
        let witness = bench.enter(3)?;
        let watch = ClientMessage::RoomJoin(RoomJoin { code, team: None });
        bench.hub.handle(&witness.session, &watch, now);
        Ok(Self {
            bench,
            now,
            host,
            guest,
            witness,
            played: vec![(started.match_id, started.seed_commitment)],
        })
    }

    fn after_matches(bench: Bench, matches: usize) -> TestResult<Self> {
        let mut table = Self::open(bench)?;
        for _ in 1..matches {
            table.forfeit();
            table.ask(&table.host);
            table.ask(&table.guest);
            table.learn_running_match()?;
        }
        table.forfeit();
        Ok(table)
    }

    fn learn_running_match(&mut self) -> TestResult {
        let lobby = self.bench.hub.lobby()?;
        let (&match_id, shared) = lobby.matches.first_key_value().ok_or("no match")?;
        let commitment = self.bench.hub.lock(shared)?.battle.commitment();
        drop(lobby);
        self.played.push((match_id, commitment));
        Ok(())
    }

    fn last(&self) -> u64 {
        self.played.last().map_or(0, |&(match_id, _)| match_id)
    }

    fn forfeit(&self) {
        let match_id = self.last();
        let forfeit = ClientMessage::Forfeit { match_id };
        self.bench
            .hub
            .handle(&self.guest.session, &forfeit, self.now);
    }

    fn ask(&self, peer: &Peer) {
        let match_id = self.last();
        let ask = ClientMessage::Rematch { match_id };
        self.bench.hub.handle(&peer.session, &ask, self.now);
    }

    fn assert_released(&mut self) -> TestResult {
        self.assert_withheld()?;
        let StorageCommand::ReleaseSeeds(released) = self.bench.stored.try_recv()? else {
            return Err("expected the release of the series".into());
        };
        let played: Vec<u64> = self.played.iter().map(|&(match_id, _)| match_id).collect();
        assert_eq!(released, played);
        let day = Duration::from_hours(24);
        self.bench.hub.expire(self.now.after(REMATCH * 2));
        self.bench.hub.drain(self.now.after(day));
        self.bench.hub.cancel_matches(self.now.after(day));
        assert!(self.bench.stored.try_recv().is_err());
        Ok(())
    }

    fn assert_withheld(&mut self) -> TestResult {
        let mut frames = Vec::new();
        for peer in [&mut self.host, &mut self.guest, &mut self.witness] {
            while let Ok(frame) = peer.frames.try_recv() {
                assert_ne!(frame[5], SEED_PUBLISHED);
                frames.push(frame);
            }
        }
        for &(played, commitment) in &self.played {
            let StorageCommand::RecordSeed {
                match_id,
                seed,
                withheld: true,
            } = self.bench.stored.try_recv()?
            else {
                return Err("expected a withheld seed".into());
            };
            assert_eq!(match_id, played);
            verify_seed(match_id, &seed.0, &commitment)?;
            for part in seed.0.as_chunks::<8>().0 {
                let told = |frame: &Bytes| frame.windows(8).any(|bytes| bytes == part);
                assert!(!frames.iter().any(told), "{match_id}");
            }
        }
        Ok(())
    }
}

#[test]
fn the_seeds_of_a_series_are_released_together_whatever_ends_it() -> TestResult {
    let exits: [(&str, Exit); 7] = [
        ("a refusal", |table| {
            let hub = &table.bench.hub;
            hub.handle(&table.guest.session, &ClientMessage::RoomLeave, table.now);
        }),
        ("a refusal of a request", |table| {
            table.ask(&table.host);
            let hub = &table.bench.hub;
            hub.handle(&table.guest.session, &ClientMessage::RoomLeave, table.now);
        }),
        ("the departure of the player who asked", |table| {
            table.ask(&table.host);
            let hub = &table.bench.hub;
            hub.handle(&table.host.session, &ClientMessage::RoomLeave, table.now);
        }),
        ("the end of the time to ask", |table| {
            table.bench.hub.expire(table.now.after(REMATCH));
        }),
        ("a request without an answer", |table| {
            table.ask(&table.guest);
            table.bench.hub.expire(table.now.after(REMATCH));
        }),
        ("the disconnection of the player who asked", |table| {
            table.ask(&table.host);
            let elsewhere = table.bench.hub.clone();
            elsewhere.disconnect(&table.host.session, table.now);
        }),
        ("the stop of the server", |table| {
            table.bench.hub.drain(table.now.after(TURN));
        }),
    ];
    for matches in [1, 3] {
        for (name, exit) in exits {
            let mut table = Table::after_matches(Bench::new()?, matches)?;
            exit(&table);
            table
                .assert_released()
                .map_err(|err| format!("{name}: {err}"))?;
            let hub = &table.bench.hub;
            assert_eq!(hub.lobby()?.kept_rooms(), 0, "{name}");
            for peer in [&table.host, &table.guest, &table.witness] {
                hub.disconnect(&peer.session, table.now);
            }
            assert_eq!(hub.lobby()?.known_players(), 0, "{name}");
        }
    }
    Ok(())
}

#[test]
fn a_stop_during_a_match_releases_its_seed_after_its_end() -> TestResult {
    let mut table = Table::open(Bench::new()?)?;
    table.bench.hub.drain(table.now.after(TURN));
    assert!(table.bench.stored.try_recv().is_err());
    table.bench.hub.cancel_matches(table.now);
    table.assert_released()
}

#[test]
fn no_seed_is_released_while_a_rematch_is_possible() -> TestResult {
    let mut table = Table::after_matches(Bench::new()?, 2)?;
    let almost = REMATCH.saturating_sub(Duration::from_millis(1));
    table.ask(&table.host);
    table.bench.hub.expire(table.now.after(almost));
    let stranger = table.bench.enter(9)?;
    for outsider in [&table.witness, &stranger] {
        let leave = ClientMessage::RoomLeave;
        let hub = &table.bench.hub;
        hub.handle(&outsider.session, &leave, table.now);
    }
    table.assert_withheld()?;
    assert!(table.bench.stored.try_recv().is_err());
    Ok(())
}

#[test]
fn a_series_is_limited_and_then_released() -> TestResult {
    let mut table = Table::after_matches(Bench::new()?, MAX_SERIES)?;
    assert_eq!(table.bench.hub.lobby()?.kept_rooms(), 0);
    table.assert_released()
}
