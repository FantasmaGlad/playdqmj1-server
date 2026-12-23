use playdqmj1_core::proto::SEED_LEN;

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
    played: Vec<(u64, [u8; SEED_LEN])>,
}

impl Table {
    fn open(bench: Bench) -> TestResult<Self> {
        let now = Moment::now();
        let (host, guest, code, _) = bench.private_match(now)?;
        let witness = bench.enter(3)?;
        let watch = ClientMessage::RoomJoin(RoomJoin { code, team: None });
        bench.hub.handle(&witness.session, &watch, now);
        Self {
            bench,
            now,
            host,
            guest,
            witness,
            played: Vec::new(),
        }
        .learn_running_match()
    }

    fn after_matches(bench: Bench, matches: usize) -> TestResult<Self> {
        let mut table = Self::open(bench)?;
        for _ in 1..matches {
            table.forfeit();
            table.ask(&table.host);
            table.ask(&table.guest);
            table = table.learn_running_match()?;
        }
        table.forfeit();
        Ok(table)
    }

    fn learn_running_match(mut self) -> TestResult<Self> {
        let lobby = self.bench.hub.lobby()?;
        let (&match_id, shared) = lobby.matches.first_key_value().ok_or("no match")?;
        let seed = self.bench.hub.lock(shared)?.battle.seed();
        drop(lobby);
        self.played.push((match_id, seed));
        Ok(self)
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

    fn assert_nothing_told_nor_stored(&mut self) {
        let mut frames = Vec::new();
        for peer in [&mut self.host, &mut self.guest, &mut self.witness] {
            while let Ok(frame) = peer.frames.try_recv() {
                assert_ne!(frame[5], SEED_PUBLISHED);
                frames.push(frame);
            }
        }
        for (match_id, seed) in &self.played {
            for part in seed.as_chunks::<8>().0 {
                let told = |frame: &Bytes| frame.windows(8).any(|bytes| bytes == part);
                assert!(!frames.iter().any(told), "{match_id}");
            }
        }
        assert!(self.bench.stored.try_recv().is_err());
    }
}

#[test]
fn whatever_ends_a_series_closes_its_room_and_tells_no_seed() -> TestResult {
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
            table.assert_nothing_told_nor_stored();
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
fn a_series_ends_with_its_sixteenth_match() -> TestResult {
    for (matches, kept) in [(MAX_SERIES - 1, 1), (MAX_SERIES, 0)] {
        let mut table = Table::after_matches(Bench::new()?, matches.into())?;
        assert_eq!(table.bench.hub.lobby()?.kept_rooms(), kept);
        table.assert_nothing_told_nor_stored();
    }
    Ok(())
}
