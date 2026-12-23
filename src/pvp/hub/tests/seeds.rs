use futures_util::FutureExt;
use playdqmj1_core::proto::{COMMITMENT_LEN, SEED_LEN, verify_seed};

use super::*;
use crate::pvp::hub::series::MAX_SERIES;

const SEED_PUBLISHED: u8 = 0xCF;

type Exit = fn(&Table);
type Seeds = Vec<(u64, [u8; SEED_LEN])>;

#[derive(Default)]
struct Received {
    before: Vec<Bytes>,
    seeds: Seeds,
    after: usize,
}

impl Peer {
    fn received(&mut self) -> TestResult<Received> {
        let mut received = Received::default();
        while let Ok(frame) = self.frames.try_recv() {
            match message(&frame)? {
                ServerMessage::SeedPublished { match_id, seed } => {
                    received.seeds.push((match_id, seed));
                }
                _ if received.seeds.is_empty() => received.before.push(frame),
                _ => received.after += 1,
            }
        }
        Ok(received)
    }
}

struct Table {
    code: RoomCode,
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
            code,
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

    fn assert_published(&mut self) -> TestResult {
        for peer in [&mut self.host, &mut self.guest, &mut self.witness] {
            let received = peer.received()?;
            assert_eq!(received.after, 0);
            assert_eq!(received.seeds.len(), self.played.len());
            for (&(match_id, seed), &(played, commitment)) in
                received.seeds.iter().zip(&self.played)
            {
                assert_eq!(match_id, played);
                verify_seed(match_id, &seed, &commitment)?;
                let parts = seed.as_chunks::<8>().0;
                let leaks = |frame: &Bytes| {
                    let mut windows = frame.windows(8);
                    windows.any(|bytes| parts.iter().any(|part| bytes == part))
                };
                assert!(!received.before.iter().any(leaks));
            }
        }
        self.bench.hub.expire(self.now.after(REMATCH * 2));
        let day = Duration::from_hours(24);
        self.bench.hub.drain(self.now.after(day));
        self.bench.hub.cancel_matches(self.now.after(day));
        for peer in [&mut self.host, &mut self.guest, &mut self.witness] {
            assert_eq!(peer.received()?.seeds, []);
        }
        Ok(())
    }

    fn assert_silent(&mut self) {
        for peer in [&mut self.host, &mut self.guest, &mut self.witness] {
            while let Ok(frame) = peer.frames.try_recv() {
                assert_ne!(frame[5], SEED_PUBLISHED);
            }
        }
    }
}

#[test]
fn the_seeds_of_a_series_are_published_together_whatever_ends_it() -> TestResult {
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
                .assert_published()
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
fn a_stop_during_a_match_publishes_its_seed_after_its_end() -> TestResult {
    let mut table = Table::open(Bench::new()?)?;
    table.bench.hub.drain(table.now.after(TURN));
    table.assert_silent();
    table.bench.hub.cancel_matches(table.now);
    table.assert_published()
}

#[test]
fn no_seed_is_published_while_a_rematch_is_possible() -> TestResult {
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
    table.assert_silent();
    let hub = &table.bench.hub;
    assert!(format!("{:?}", hub.lobby()?).contains("Series(2 matches)"));
    let room = hub.lobby()?.last_room(table.host.session.key_id());
    let series = format!("{:?}", hub.lobby()?.room(room.ok_or("room")?));
    assert!(!series.contains("seed"), "{series}");
    Ok(())
}

#[test]
fn a_player_who_returns_after_the_match_receives_the_seeds() -> TestResult {
    let mut table = Table::after_matches(Bench::new()?, 2)?;
    let former = std::mem::replace(&mut table.guest, table.bench.enter(2)?);
    table.bench.hub.disconnect(&former.session, table.now);
    table.bench.hub.expire(table.now.after(REMATCH));
    table.assert_published()
}

#[test]
fn every_connection_of_a_player_receives_the_seeds_once() -> TestResult {
    let mut table = Table::after_matches(Bench::new()?, 2)?;
    let mut others = [table.bench.enter(1)?, table.bench.enter(2)?];
    let watch = ClientMessage::RoomJoin(RoomJoin {
        code: table.code,
        team: None,
    });
    let hub = &table.bench.hub;
    hub.handle(&others[0].session, &watch, table.now);
    hub.expire(table.now.after(REMATCH));
    let played: Vec<u64> = table.played.iter().map(|&(match_id, _)| match_id).collect();
    for peer in &mut others {
        let seeds = peer.received()?.seeds;
        let published: Vec<u64> = seeds.iter().map(|&(match_id, _)| match_id).collect();
        assert_eq!(published, played);
    }
    table.assert_published()
}

#[test]
fn a_player_who_returns_to_its_match_receives_the_seed_once() -> TestResult {
    let mut table = Table::open(Bench::new()?)?;
    let match_id = table.last();
    table.bench.hub.disconnect(&table.guest.session, table.now);
    table.guest = table.bench.enter(2)?;
    let resume = ClientMessage::Resume { match_id };
    let hub = &table.bench.hub;
    hub.handle(&table.guest.session, &resume, table.now);
    table.forfeit();
    table.assert_silent();
    table.bench.hub.expire(table.now.after(REMATCH));
    table.assert_published()
}

#[test]
fn a_player_of_many_series_receives_every_seed_without_eviction() -> TestResult {
    const SERIES: usize = 6;
    for (waiting_frames, matches, kept) in [(64, usize::from(MAX_SERIES) - 1, 1), (8, 2, 0)] {
        let bench = Bench::waiting_for(waiting_frames)?;
        let now = Moment::now();
        let (mut host, mut guest) = (bench.enter(1)?, bench.enter(2)?);
        let mut told = [Vec::new(), Vec::new()];
        let mut played = Vec::new();
        for _ in 0..SERIES {
            let (_, started) = bench.meet(&mut host, &mut guest, now)?;
            let mut match_id = started.match_id;
            for left in (0..matches).rev() {
                played.push(match_id);
                let forfeit = ClientMessage::Forfeit { match_id };
                bench.hub.handle(&guest.session, &forfeit, now);
                for (peer, told) in [&mut host, &mut guest].into_iter().zip(&mut told) {
                    told.extend(peer.received()?.seeds);
                }
                if left > 0 {
                    for peer in [&host, &guest] {
                        let ask = ClientMessage::Rematch { match_id };
                        bench.hub.handle(&peer.session, &ask, now);
                    }
                    match_id = host.started()?.match_id;
                    guest.started()?;
                }
            }
        }
        assert_eq!(bench.hub.lobby()?.kept_rooms(), kept);
        bench.hub.drain(now);
        for (peer, told) in [&mut host, &mut guest].into_iter().zip(&mut told) {
            assert!(peer.session.evicted().now_or_never().is_none());
            told.extend(peer.received()?.seeds);
            let told: Vec<u64> = told.iter().map(|&(match_id, _)| match_id).collect();
            assert_eq!(told, played);
        }
    }
    Ok(())
}

#[test]
fn a_series_is_limited_and_then_published() -> TestResult {
    let mut table = Table::after_matches(Bench::new()?, usize::from(MAX_SERIES))?;
    assert_eq!(table.bench.hub.lobby()?.kept_rooms(), 0);
    table.assert_published()
}

#[test]
fn a_match_without_a_room_publishes_its_seed_after_its_end() -> TestResult {
    for stop in [false, true] {
        let bench = Bench::new()?;
        let now = Moment::now();
        let (mut first, mut second, started) = bench.ranked_match(now)?;
        let match_id = started.match_id;
        if stop {
            bench.hub.cancel_matches(now);
        } else {
            let forfeit = ClientMessage::Forfeit { match_id };
            bench.hub.handle(&second.session, &forfeit, now);
            assert_eq!(first.received()?.seeds, []);
            bench.hub.settle(match_id, None);
        }
        let ends = [first.received()?, second.received()?];
        assert_eq!(ends[0].seeds, ends[1].seeds);
        for received in &ends {
            let [(published, seed)] = received.seeds[..] else {
                return Err("one seed".into());
            };
            assert_eq!(published, match_id);
            verify_seed(match_id, &seed, &started.seed_commitment)?;
            let mut told = received.before.iter().map(|frame| message(frame));
            assert!(told.any(|told| matches!(told, Ok(ServerMessage::MatchEnded(_)))));
        }
    }
    Ok(())
}
