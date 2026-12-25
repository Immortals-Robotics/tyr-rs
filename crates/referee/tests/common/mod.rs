//! A game controller and a ball to drive the module with.

// Each test file uses its own part of this.
#![allow(dead_code, unreachable_pub)]

use base::msg::raw::{Command, Referee, SourceTime};
use base::msg::{BallState, GameState, RefereeState, TickInfo};
use base::{Duration, TeamColor, Timestamp, Vec2};
use referee::{Input, RefereeCfg, State, tick};

pub const YELLOW: TeamColor = TeamColor::Yellow;
pub const BLUE: TeamColor = TeamColor::Blue;

/// How often the game controller sends.
pub const PACKET_PERIOD: Duration = Duration::from_millis(25);

pub fn ms(ms: i64) -> Duration {
    Duration::from_millis(ms)
}

pub struct Match {
    pub state: State,
    pub cfg: RefereeCfg,
    pub now: Timestamp,
    /// What the game controller repeats. `None` while it is silent.
    pub packet: Option<Referee>,
    /// Whether the game controller says how much time is left.
    pub countdown: bool,
    pub ball: Option<Vec2>,
    /// Whether vision sees the ball. While it does not, the ball stays where it was put.
    pub ball_seen: bool,
    ball_last_seen: Timestamp,
    pub out: RefereeState,
    /// How often the module ticks. Packets go out every [`PACKET_PERIOD`] whatever this is.
    pub tick_period: Duration,
    next_packet: Timestamp,
    ticks: u64,
}

impl Match {
    pub fn new() -> Self {
        let start = Timestamp::from_nanos(5_000_000_000);
        Self {
            state: State::default(),
            cfg: RefereeCfg::default(),
            now: start,
            packet: None,
            countdown: true,
            ball: Some(Vec2::new(100.0, -200.0)),
            ball_seen: true,
            ball_last_seen: start,
            out: RefereeState::default(),
            tick_period: ms(5),
            next_packet: start,
            ticks: 0,
        }
    }

    /// The game controller gives a new command, with the countdown it starts for it, and the
    /// module ticks once. The first command has counter 0, as after a start of the game
    /// controller.
    pub fn command(&mut self, command: Command) -> GameState {
        let before = self.packet.unwrap_or_default();
        let time_left = match command {
            // The one packet of a goal has the countdown of the command it interrupts.
            Command::Goal { .. } => before.action_time_left.unwrap_or_default(),
            Command::FreeKick { .. } => ms(5_000),
            Command::PrepareKickoff { .. } | Command::PreparePenalty { .. } | Command::NormalStart => {
                ms(10_000)
            }
            Command::BallPlacement { .. } => ms(30_000),
            _ => ms(0),
        };
        self.packet = Some(Referee {
            command,
            command_counter: before.command_counter + u32::from(self.packet.is_some()),
            command_time: self.gc_time(self.now),
            action_time_left: self.countdown.then_some(time_left),
            ..before
        });
        self.next_packet = self.now;
        self.step();
        self.out.game
    }

    /// One tick of the module, with the packets that are due.
    pub fn step(&mut self) {
        let mut packets = Vec::new();
        while self.next_packet <= self.now {
            let sent = self.gc_time(self.next_packet);
            if let Some(packet) = &mut self.packet {
                packets.push(Referee { arrival: self.next_packet, sent, ..*packet });
                // The game controller counts while the game is on or a ball is being placed.
                let counts = !matches!(
                    packet.command,
                    Command::Halt
                        | Command::Stop
                        | Command::PrepareKickoff { .. }
                        | Command::PreparePenalty { .. }
                        | Command::Timeout { .. }
                );
                if let (true, Some(left)) = (counts, &mut packet.action_time_left) {
                    *left -= PACKET_PERIOD;
                }
            }
            self.next_packet += PACKET_PERIOD;
        }
        self.tick_with(&packets);
    }

    /// One tick of the module with exactly these packets, whatever the game controller in
    /// here would send.
    pub fn tick_with(&mut self, packets: &[Referee]) {
        if self.ball_seen {
            self.ball_last_seen = self.now;
        }
        let ball = self.ball.map(|at| BallState {
            position: at.extend(0.0),
            last_seen: self.ball_last_seen,
            ..Default::default()
        });
        let info = TickInfo { index: self.ticks, time: self.now, dt: self.tick_period };
        tick(&mut self.state, &Input { tick: info, packets, ball }, &self.cfg, &mut self.out);
        self.ticks += 1;
        self.now += self.tick_period;
    }

    /// Ticks for `span`.
    pub fn run(&mut self, span: Duration) {
        let end = self.now + span;
        while self.now < end {
            self.step();
        }
    }

    /// Ticks until the game state is `game`. Returns how long after the call the tick that
    /// changed it was, or `None` if there was none within `limit`.
    pub fn run_until(&mut self, game: GameState, limit: Duration) -> Option<Duration> {
        let start = self.now;
        while self.now - start <= limit {
            let time = self.now;
            self.step();
            if self.out.game == game {
                return Some(time - start);
            }
        }
        None
    }

    pub fn move_ball(&mut self, by: Vec2) {
        self.ball = Some(self.ball.expect("there is a ball") + by);
    }

    pub fn game(&self) -> GameState {
        self.out.game
    }

    /// The game controller's clock is not ours.
    pub fn gc_time(&self, ours: Timestamp) -> SourceTime {
        SourceTime::from_nanos(ours.as_nanos() + 1_750_000_000_000_000_000)
    }
}
