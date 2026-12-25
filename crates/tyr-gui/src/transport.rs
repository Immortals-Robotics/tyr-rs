//! The one time cursor. Every pane shows the session at [`Transport::cursor`], and every
//! control that moves through time goes through here.

use base::{Duration, Timestamp};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    /// The cursor stays at the newest record of a live session.
    Follow,
    Paused,
    /// The cursor moves at [`Transport::speed`].
    Playing,
}

pub const SPEEDS: [f32; 7] = [0.1, 0.25, 0.5, 1.0, 2.0, 5.0, 10.0];

#[derive(Clone, Copy, Debug)]
pub struct Transport {
    pub cursor: Timestamp,
    pub mode: Mode,
    /// Session seconds per second while playing.
    pub speed: f32,
}

impl Default for Transport {
    fn default() -> Self {
        Self { cursor: Timestamp::default(), mode: Mode::Paused, speed: 1.0 }
    }
}

impl Transport {
    /// A session was opened: a live one is followed, a finished one plays from its start.
    pub fn open(&mut self, range: (Timestamp, Timestamp), live: bool) {
        (self.cursor, self.mode) = if live { (range.1, Mode::Follow) } else { (range.0, Mode::Playing) };
    }

    /// Moves the cursor by one frame of `wall` seconds. `range` is the first and the newest
    /// timestamp of the session, `live` whether it can still grow.
    pub fn advance(&mut self, wall: f64, range: (Timestamp, Timestamp), live: bool) {
        match self.mode {
            Mode::Follow if live => self.cursor = range.1,
            // The session ended under the cursor.
            Mode::Follow => (self.cursor, self.mode) = (range.1, Mode::Paused),
            Mode::Paused => {}
            Mode::Playing => {
                self.cursor += Duration::from_secs_f64(wall * f64::from(self.speed));
                if self.cursor >= range.1 {
                    // Caught up: with a live session there is nothing left to play but live.
                    (self.cursor, self.mode) = (range.1, if live { Mode::Follow } else { Mode::Paused });
                }
            }
        }
        self.cursor = self.cursor.clamp(range.0, range.1);
    }

    /// Puts the cursor at `time`. Looking at a moment means staying there, so this pauses.
    pub fn seek(&mut self, time: Timestamp) {
        (self.cursor, self.mode) = (time, Mode::Paused);
    }

    /// What the space bar does.
    pub fn toggle(&mut self, range: (Timestamp, Timestamp)) {
        self.mode = match self.mode {
            Mode::Follow | Mode::Playing => Mode::Paused,
            Mode::Paused => {
                if self.cursor >= range.1 {
                    self.cursor = range.0;
                }
                Mode::Playing
            }
        };
    }

    /// Back to the newest record of a live session.
    pub fn follow(&mut self) {
        self.mode = Mode::Follow;
    }

    /// One tick forwards or backwards. `starts` is when the ticks of the stream to step by
    /// started, oldest first. Stops at the first and the last one.
    pub fn step(&mut self, starts: &[Timestamp], forward: bool) {
        let target = if forward {
            starts.get(starts.partition_point(|start| *start <= self.cursor))
        } else {
            starts.partition_point(|start| *start < self.cursor).checked_sub(1).map(|at| &starts[at])
        };
        if let Some(target) = target {
            self.seek(*target);
        } else {
            self.mode = Mode::Paused;
        }
    }

    /// The next faster or slower entry of [`SPEEDS`].
    pub fn change_speed(&mut self, faster: bool) {
        let at = SPEEDS.iter().position(|speed| *speed >= self.speed).unwrap_or(SPEEDS.len() - 1);
        let next = if faster { (at + 1).min(SPEEDS.len() - 1) } else { at.saturating_sub(1) };
        self.speed = SPEEDS[next];
    }

    /// Whether the cursor moves by itself, so that the window must keep repainting.
    pub fn is_moving(&self, live: bool) -> bool {
        match self.mode {
            Mode::Follow => live,
            Mode::Paused => false,
            Mode::Playing => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: f64) -> Timestamp {
        Timestamp::from_secs_f64(seconds)
    }

    #[test]
    fn a_finished_session_plays_from_its_start_and_stops_at_its_end() {
        let range = (at(10.0), at(12.0));
        let mut transport = Transport::default();
        transport.open(range, false);
        assert_eq!((transport.cursor, transport.mode), (at(10.0), Mode::Playing));
        transport.advance(0.5, range, false);
        assert_eq!(transport.cursor, at(10.5));
        transport.speed = 10.0;
        transport.advance(0.5, range, false);
        assert_eq!((transport.cursor, transport.mode), (at(12.0), Mode::Paused));
        // Space at the end plays it again.
        transport.toggle(range);
        assert_eq!((transport.cursor, transport.mode), (at(10.0), Mode::Playing));
    }

    #[test]
    fn a_live_session_is_followed_until_it_ends() {
        let mut transport = Transport::default();
        transport.open((at(0.0), at(5.0)), true);
        assert_eq!((transport.cursor, transport.mode), (at(5.0), Mode::Follow));
        transport.advance(0.016, (at(0.0), at(5.1)), true);
        assert_eq!(transport.cursor, at(5.1));
        transport.advance(0.016, (at(0.0), at(5.1)), false);
        assert_eq!((transport.cursor, transport.mode), (at(5.1), Mode::Paused));
    }

    #[test]
    fn playing_into_the_live_end_becomes_following() {
        let range = (at(0.0), at(5.0));
        let mut transport = Transport { cursor: at(4.0), mode: Mode::Playing, speed: 2.0 };
        transport.advance(1.0, range, true);
        assert_eq!((transport.cursor, transport.mode), (at(5.0), Mode::Follow));
    }

    #[test]
    fn seeking_pauses() {
        let mut transport = Transport { cursor: at(1.0), mode: Mode::Follow, speed: 1.0 };
        transport.seek(at(0.5));
        assert_eq!((transport.cursor, transport.mode), (at(0.5), Mode::Paused));
        transport.advance(1.0, (at(0.0), at(9.0)), true);
        assert_eq!(transport.cursor, at(0.5), "a paused cursor stays while the session grows");
    }

    #[test]
    fn stepping_goes_tick_by_tick() {
        let starts = [at(1.0), at(1.01), at(1.02)];
        let mut transport = Transport { cursor: at(1.005), mode: Mode::Playing, speed: 1.0 };
        transport.step(&starts, true);
        assert_eq!((transport.cursor, transport.mode), (at(1.01), Mode::Paused));
        transport.step(&starts, true);
        assert_eq!(transport.cursor, at(1.02));
        transport.step(&starts, true);
        assert_eq!(transport.cursor, at(1.02), "no tick after the last");
        transport.step(&starts, false);
        transport.step(&starts, false);
        assert_eq!(transport.cursor, at(1.0));
        transport.step(&starts, false);
        assert_eq!(transport.cursor, at(1.0), "no tick before the first");
        transport.step(&[], true);
        assert_eq!(transport.cursor, at(1.0));
    }

    #[test]
    fn speed_moves_through_the_list() {
        let mut transport = Transport::default();
        transport.change_speed(true);
        assert_eq!(transport.speed, 2.0);
        (0..10).for_each(|_| transport.change_speed(true));
        assert_eq!(transport.speed, 10.0);
        (0..10).for_each(|_| transport.change_speed(false));
        assert_eq!(transport.speed, 0.1);
    }
}
