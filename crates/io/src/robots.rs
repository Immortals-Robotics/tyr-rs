//! The stack's end of the link to the newer robots: what `docs/robot-link.md` asks of the
//! program that commands them, beyond the datagrams themselves. The sockets are the shell's.
//!
//! A command names its kick by an id, and a robot fires once for each id. [`Peer`] chooses the
//! ids, so that a kick that is commanded tick after tick is one kick, and a copy or a late
//! datagram cannot make it two.

use base::{Duration, Timestamp};
use proto::robot::udp::{self, Command, Status};

/// A kick that is still commanded after the robot reported it is armed again this much later.
/// A ball that was kicked is gone by then; one that is still there was not kicked hard enough.
pub const REARM: Duration = Duration::from_millis(100);

const LINK_TIMEOUT: Duration = Duration::from_millis(udp::LINK_TIMEOUT_MS as i64);

/// One robot, as the program that commands it knows it.
#[derive(Clone, Copy, Debug, Default)]
pub struct Peer {
    /// Of the kick that is under way, or of the last one that was.
    kick_id: u8,
    /// While the kick `kick_id` is under way: when a command last asked for it. The robot has
    /// not said that it fired it. Asked for again within [`REARM`] it is still the same kick, so
    /// that one tick without it does not make it two.
    asked: Option<Timestamp>,
    /// When the robot last reported a kick that it had not reported before.
    fired_at: Option<Timestamp>,
    /// The newest status of our session: when it came, its `seq`, and the kick it reports.
    heard: Option<(Timestamp, u32, u8)>,
}

impl Peer {
    /// Completes a command from [`robot_command`](crate::convert::robot_command) with what the
    /// link adds. `seq` has to be one more than in the last command to this robot.
    pub fn stamp(&mut self, command: &mut Command, session: u32, seq: u32, now: Timestamp) {
        command.session = session;
        command.seq = seq;
        command.kick_id = 0;
        let wanted = !command.halt && command.kick_speed > 0.0;
        let fired = self.heard.map_or(0, |(_, _, fired)| fired);
        // Fired, or not asked for again in time: the next one is another kick.
        if self.asked.is_some_and(|asked| fired == self.kick_id || !wanted && now - asked >= REARM) {
            self.asked = None;
        }
        // Whatever the robot fired and whenever we asked for it, that ball is still leaving. No
        // id is sent meanwhile, since a robot that restarts would fire the old one again.
        let resting = self.fired_at.is_some_and(|at| now - at < REARM);
        if !wanted || resting {
            return;
        }
        if self.asked.is_none() {
            self.kick_id = next_id(self.kick_id, fired);
        }
        self.asked = Some(now);
        command.kick_id = self.kick_id;
    }

    /// Takes in a status from this robot. False when it is to be ignored: it answers another
    /// program's session, or it is a copy, or a newer one overtook it.
    ///
    /// After [`udp::LINK_TIMEOUT_MS`] without a status any number is new: a robot that restarted
    /// counts from the start again.
    pub fn on_status(&mut self, status: &Status, session: u32, now: Timestamp) -> bool {
        if status.session != session {
            return false;
        }
        let new =
            self.heard.is_none_or(|(at, seq, _)| udp::newer(status.seq, seq) || now - at > LINK_TIMEOUT);
        if new {
            let before = self.heard.map_or(0, |(_, _, fired)| fired);
            if status.kick_id != 0 && status.kick_id != before {
                self.fired_at = Some(now);
            }
            self.heard = Some((now, status.seq, status.kick_id));
        }
        new
    }

    /// When the newest status came.
    pub fn heard_at(&self) -> Option<Timestamp> {
        self.heard.map(|(at, _, _)| at)
    }
}

/// The id after `last`: not 0, which is no kick, and not the one the robot fired last, which it
/// would take for done.
fn next_id(last: u8, fired: u8) -> u8 {
    let mut id = last;
    loop {
        id = id.wrapping_add(1);
        if id != 0 && id != fired {
            return id;
        }
    }
}

#[cfg(test)]
mod tests {
    use base::rng::Rng;
    use proto::robot::udp::Firmware;
    use testkit::for_seeds;

    use super::*;

    const SESSION: u32 = 77;

    fn at(ms: i64) -> Timestamp {
        Timestamp::ZERO + Duration::from_millis(ms)
    }

    fn kicking() -> Command {
        Command { robot: 3, charge: true, kick_speed: 4.0, vx: 1.0, ..Command::default() }
    }

    fn stamped(peer: &mut Peer, mut command: Command, seq: u32, ms: i64) -> Command {
        peer.stamp(&mut command, SESSION, seq, at(ms));
        command
    }

    fn fired(peer: &mut Peer, seq: u32, kick_id: u8, ms: i64) -> bool {
        peer.on_status(
            &Status { robot: 3, session: SESSION, seq, kick_id, ..Status::default() },
            SESSION,
            at(ms),
        )
    }

    fn quiet() -> Command {
        Command { kick_speed: 0.0, ..kicking() }
    }

    #[test]
    fn a_kick_keeps_its_id_while_it_is_commanded() {
        let mut peer = Peer::default();
        assert_eq!(stamped(&mut peer, quiet(), 1, 0).kick_id, 0);
        let first = stamped(&mut peer, kicking(), 2, 10);
        assert_eq!((first.session, first.seq, first.kick_id), (SESSION, 2, 1));
        for tick in 0..50 {
            assert_eq!(stamped(&mut peer, kicking(), 3 + tick, 20 + i64::from(tick)).kick_id, 1);
        }
        assert_eq!(stamped(&mut peer, quiet(), 60, 100).kick_id, 0);
        assert_eq!(stamped(&mut peer, quiet(), 61, 169).kick_id, 0);
        assert_eq!(stamped(&mut peer, kicking(), 62, 180).kick_id, 2, "asked for again: another kick");
        assert_eq!(stamped(&mut peer, Command { halt: true, ..kicking() }, 63, 300).kick_id, 0);
        assert_eq!(stamped(&mut peer, Command { kick_speed: f32::NAN, ..kicking() }, 64, 310).kick_id, 0);
        assert_eq!(stamped(&mut peer, kicking(), 65, 320).kick_id, 3);
    }

    /// Prevents: the kick is left out of one tick, the next tick takes it for a new one, and the
    /// robot fires twice within 30 ms into a ball that is just leaving.
    #[test]
    fn a_tick_without_the_kick_does_not_make_it_two() {
        let mut peer = Peer::default();
        assert_eq!(stamped(&mut peer, kicking(), 1, 0).kick_id, 1);
        assert_eq!(stamped(&mut peer, quiet(), 2, 10).kick_id, 0);
        assert_eq!(stamped(&mut peer, kicking(), 3, 20).kick_id, 1, "not fired: it is still that kick");
        assert_eq!(stamped(&mut peer, quiet(), 4, 119).kick_id, 0);
        assert_eq!(stamped(&mut peer, kicking(), 5, 130).kick_id, 1, "99 ms since it was asked for");

        assert!(fired(&mut peer, 1, 1, 135));
        assert_eq!(stamped(&mut peer, quiet(), 6, 140).kick_id, 0);
        for (seq, ms) in [(7, 150), (8, 234)] {
            assert_eq!(stamped(&mut peer, kicking(), seq, ms).kick_id, 0, "{ms}: fired, and nothing new");
        }
        assert_eq!(stamped(&mut peer, kicking(), 9, 235).kick_id, 2, "100 ms after we knew");

        // Also when nobody asked for a kick in between.
        assert!(fired(&mut peer, 2, 2, 245));
        assert_eq!(stamped(&mut peer, quiet(), 10, 250).kick_id, 0);
        assert_eq!(stamped(&mut peer, quiet(), 11, 344).kick_id, 0);
        assert_eq!(stamped(&mut peer, kicking(), 12, 345).kick_id, 3);
    }

    /// Prevents: the commands that take the kick back are lost, the robot fires at the last
    /// moment, and its report comes when we have given the kick up. The next kick, asked for just
    /// then, is fired 15 ms after the first.
    #[test]
    fn a_kick_that_is_reported_late_still_gets_its_rest() {
        let mut peer = Peer::default();
        assert_eq!(stamped(&mut peer, kicking(), 1, 0).kick_id, 1);
        for tick in 1..=10 {
            assert_eq!(stamped(&mut peer, quiet(), 1 + tick, i64::from(tick) * 10).kick_id, 0);
        }
        assert!(fired(&mut peer, 1, 1, 105));
        for (seq, ms) in [(12, 110), (13, 204)] {
            assert_eq!(stamped(&mut peer, kicking(), seq, ms).kick_id, 0, "{ms}");
        }
        assert_eq!(stamped(&mut peer, kicking(), 14, 205).kick_id, 2);
    }

    #[test]
    fn a_kick_that_was_fired_and_is_still_wanted_is_armed_again() {
        let mut peer = Peer::default();
        assert_eq!(stamped(&mut peer, kicking(), 1, 0).kick_id, 1);
        assert!(fired(&mut peer, 1, 0, 5));
        assert_eq!(stamped(&mut peer, kicking(), 2, 10).kick_id, 1, "not fired yet");
        assert!(fired(&mut peer, 2, 1, 15));
        // Not the old id either: a robot that restarts now would fire it once more.
        assert_eq!(stamped(&mut peer, kicking(), 3, 20).kick_id, 0, "the ball is just leaving");
        assert_eq!(stamped(&mut peer, kicking(), 4, 114).kick_id, 0);
        assert_eq!(stamped(&mut peer, kicking(), 5, 115).kick_id, 2);
        assert_eq!(stamped(&mut peer, kicking(), 6, 500).kick_id, 2, "and that one has not been fired");
    }

    /// Prevents: a robot reports a kick, restarts and fires once more, and the kick after that is
    /// armed at once, into the ball that is just leaving.
    #[test]
    fn a_kick_that_a_restarted_robot_fires_counts_from_then() {
        let mut peer = Peer::default();
        assert_eq!(stamped(&mut peer, kicking(), 1, 0).kick_id, 1);
        assert!(fired(&mut peer, 1, 1, 5));
        assert_eq!(stamped(&mut peer, kicking(), 2, 10).kick_id, 0);
        assert!(fired(&mut peer, 1, 0, 200), "it is back, and has fired nothing");
        assert_eq!(stamped(&mut peer, kicking(), 3, 210).kick_id, 2, "which it fires");
        assert!(fired(&mut peer, 2, 2, 215));
        assert_eq!(stamped(&mut peer, kicking(), 4, 220).kick_id, 0);
        assert_eq!(stamped(&mut peer, kicking(), 5, 314).kick_id, 0);
        assert_eq!(stamped(&mut peer, kicking(), 6, 315).kick_id, 3);
    }

    #[test]
    fn an_id_is_never_the_one_the_robot_has_done() {
        let mut peer = Peer::default();
        assert!(fired(&mut peer, 1, 2, 0), "from before this program had armed anything");
        assert_eq!(stamped(&mut peer, kicking(), 1, 100).kick_id, 1);
        stamped(&mut peer, quiet(), 2, 200);
        assert_eq!(stamped(&mut peer, kicking(), 3, 210).kick_id, 3, "2 would never fire");
        // Around the end of the range, where 0 is no kick.
        assert_eq!([254, 255, 1].map(|last| next_id(last, 9)), [255, 1, 2]);
        assert_eq!([(255, 1), (1, 2), (254, 255)].map(|(last, fired)| next_id(last, fired)), [2, 3, 1]);
    }

    #[test]
    fn a_status_counts_once_and_in_order() {
        let mut peer = Peer::default();
        assert_eq!(peer.heard_at(), None);
        assert!(fired(&mut peer, 10, 0, 0));
        assert!(!fired(&mut peer, 10, 0, 1), "a copy");
        assert!(!fired(&mut peer, 9, 0, 2), "overtaken");
        assert!(fired(&mut peer, 12, 0, 3));
        assert_eq!(peer.heard_at(), Some(at(3)));
        let foreign = Status { robot: 3, session: SESSION + 1, seq: 13, ..Status::default() };
        assert!(!peer.on_status(&foreign, SESSION, at(4)), "it obeys somebody else");
        assert!(!fired(&mut peer, 1, 0, 103), "100 ms is not yet silence");
        assert!(fired(&mut peer, 1, 0, 104), "a robot that restarted counts from the start");
    }

    /// One datagram on its way.
    struct InFlight {
        due: i64,
        bytes: Vec<u8>,
    }

    /// A network that loses, copies and delays datagrams, so that they also overtake each other.
    fn deliver(rng: &mut Rng, loss: f32, now: i64, bytes: &[u8], queue: &mut Vec<InFlight>) {
        if rng.f32() < loss {
            return;
        }
        let copies = if rng.f32() < 0.05 { 2 } else { 1 };
        for _ in 0..copies {
            queue.push(InFlight { due: now + (rng.next_u64() % 30) as i64, bytes: bytes.to_vec() });
        }
    }

    fn arrived(now: i64, queue: &mut Vec<InFlight>) -> Vec<Vec<u8>> {
        let (due, later) = std::mem::take(queue).into_iter().partition(|datagram| datagram.due <= now);
        *queue = later;
        due.into_iter().map(|datagram| datagram.bytes).collect()
    }

    /// The program and the firmware's rules, each at one end of a bad network, a millisecond at a
    /// time. The program ticks every 10 ms, kicks in episodes, and halts at the end.
    #[test]
    fn a_bad_network_only_costs_time() {
        for_seeds(200, |seed| {
            let mut rng = Rng::new(seed);
            let loss = [0.0, 0.1, 0.5][(seed % 3) as usize];
            let (mut peer, mut robot) = (Peer::default(), Firmware::new(3));
            let (mut down, mut up) = (vec![], vec![]);
            let mut seq = 0;
            let mut armed = 0;
            // By episode, with the pause after each, in which its last commands still arrive.
            let mut kicks = [0; 5];
            let (mut last_id, mut last_kick) = (0, None);
            // What the robot last accepted, and the newest halt that it must not go back behind.
            let (mut obeyed, mut halted_from) = (0, None);
            for now in 0..3000 {
                let halting = now >= 2500;
                let wants_kick = !halting && (now / 400) % 2 == 1;
                if now % 10 == 0 {
                    let command = Command {
                        halt: halting,
                        kick_speed: if wants_kick { 4.0 } else { 0.0 },
                        ..kicking()
                    };
                    seq += 1;
                    let command = stamped(&mut peer, command, seq, now);
                    if command.kick_id != 0 && command.kick_id != last_id {
                        armed += 1;
                        last_id = command.kick_id;
                    }
                    if halting {
                        halted_from.get_or_insert(seq);
                    }
                    let mut bytes = [0; Command::LEN];
                    command.encode(&mut bytes);
                    deliver(&mut rng, loss, now, &bytes, &mut down);
                }
                for bytes in arrived(now, &mut down) {
                    if robot.on_datagram(now as u64, &bytes) {
                        let accepted = Command::decode(&bytes).unwrap().seq;
                        assert!(accepted > obeyed, "seed {seed}: {accepted} after {obeyed}");
                        obeyed = accepted;
                    }
                }
                if halted_from.is_some_and(|from| obeyed >= from) {
                    assert!(robot.command(now as u64).is_none(), "seed {seed}: it moves after a halt");
                }
                // The ball is at the kicker all the time.
                if robot.kick(now as u64).is_some() {
                    kicks[(now as usize + 400) / 800] += 1;
                    let rest = last_kick.replace(now).map_or(i64::MAX, |last| now - last);
                    assert!(rest >= 100, "seed {seed}: a kick {rest} ms after the one before");
                }
                let total: u32 = kicks.iter().sum();
                assert!(total <= armed, "seed {seed}: {total} kicks for {armed} that were armed");
                if now % 10 == 5
                    && let Some(status) = robot.status(now as u64, &Status::default())
                {
                    let mut bytes = [0; Status::LEN];
                    status.encode(&mut bytes);
                    deliver(&mut rng, loss, now, &bytes, &mut up);
                }
                for bytes in arrived(now, &mut up) {
                    peer.on_status(&Status::decode(&bytes).unwrap(), SESSION, at(now));
                }
            }
            // An episode is 40 commands, and the first one to get through fires. The next id is armed
            // 100 ms after the report of the kick came, so more than 100 ms after the kick: four fit
            // in. Without losses it takes at most 180 ms (10 to the next status, 30 back, the 100,
            // the tick after that, and 30 there), so at least three do.
            let least = if loss == 0.0 { 3 } else { 1 };
            assert!(kicks[1..4].iter().all(|n| (least..=4).contains(n)), "seed {seed}: {kicks:?}");
            assert_eq!((kicks[0], kicks[4]), (0, 0), "seed {seed}: a kick that nobody asked for");
            assert!(robot.command(3000).is_none(), "seed {seed}");
        });
    }

    #[test]
    fn either_end_can_restart() {
        let mut robot = Firmware::new(3);
        let mut peer = Peer::default();
        let send = |robot: &mut Firmware, peer: &mut Peer, session: u32, seq: u32, ms: i64| {
            let mut command = kicking();
            peer.stamp(&mut command, session, seq, at(ms));
            let mut bytes = [0; Command::LEN];
            command.encode(&mut bytes);
            robot.on_datagram(ms as u64, &bytes)
        };
        let report = |robot: &mut Firmware, peer: &mut Peer, session: u32, ms: i64| {
            let status = robot.status(ms as u64, &Status::default()).unwrap();
            peer.on_status(&status, session, at(ms))
        };
        for tick in 0..100 {
            assert!(send(&mut robot, &mut peer, SESSION, 1000 + tick, i64::from(tick) * 10));
            assert!(report(&mut robot, &mut peer, SESSION, i64::from(tick) * 10));
        }
        assert!(robot.kick(990).is_some());

        // The robot restarts and is back after a second. It knows nothing, and counts from 1.
        let mut robot = Firmware::new(3);
        assert!(send(&mut robot, &mut peer, SESSION, 1200, 2000));
        assert!(report(&mut robot, &mut peer, SESSION, 2000), "its first status is new again");
        assert!(robot.kick(2000).is_some(), "and the kick that is armed is one it has not fired");

        // The program restarts at once, with another session that counts from 1, while the robot
        // still obeys the old one.
        let mut peer = Peer::default();
        assert!(!send(&mut robot, &mut peer, SESSION + 1, 1, 2050));
        assert!(!send(&mut robot, &mut peer, SESSION + 1, 2, 2100));
        assert!(send(&mut robot, &mut peer, SESSION + 1, 3, 2101), "from the timeout on");
        assert!(report(&mut robot, &mut peer, SESSION + 1, 2101));
        assert!(robot.kick(2101).is_some(), "the ids of the old session mean nothing");
    }
}
