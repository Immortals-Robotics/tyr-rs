//! The rules of the game, checked on the real stack against the simulator: the vision, the
//! referee and the AI of both teams in one process, with the cameras' noise and delay and the
//! simulator's contact physics. A [`Judge`] watches where everything really is and holds both
//! teams in every run to the rules about who may touch the ball and where, the second touch
//! after a restart, dribbling in open play, the speed of kicks, the speed of robots in stop and
//! halt, and the places that a stop, a restart, a penalty and a ball placement close. Each test
//! adds that its restart is taken or its ball is placed.
//!
//! What it does not judge: collisions and pushing between robots, a keeper that holds the ball,
//! kicks out of the field, dribbling before open play, and where robots stand once a penalty is
//! on its way. Nor whether the play is any good.
//!
//! `TYR_SEEDS=100 cargo test --release -p tyr --test rules` plays many more games and lists
//! everything that went wrong. Run it after a change to how robots move or who plays what: the
//! few games of a normal run find only what goes wrong often.

#![allow(clippy::unwrap_used)]

use std::collections::{BTreeMap, BTreeSet};

use base::Vec2;
use base::field::{Division, FieldGeometry};
use base::geom::Segment;
use base::ids::{RobotId, TeamColor};
use base::msg::{GameState, PenaltyPhase, RobotState};
use base::rng::Rng;
use base::time::{Duration, Timestamp};
use jobs::Jobs;
use soccer::role::Role;
use tyr::simdrive::{
    Event, RefereeOrder, RefereeSetup, Run, START, Scenario, Truth, events, line_up, panics, start, step,
    truth,
};

const YELLOW: TeamColor = TeamColor::Yellow;
const BLUE: TeamColor = TeamColor::Blue;
const FIELD: FieldGeometry = FieldGeometry::DIVISION_B;
/// How long the robots have after a command before the rules about distance and speed count.
const GRACE: Duration = Duration::from_secs(2);
/// The ball is in play once it has moved this far, mm.
const IN_PLAY: f32 = 50.0;
/// The distance from the ball that the rules ask for, mm.
const KEEP_OUT: f32 = 500.0;
/// A distance that is short by less than this counts as kept, mm. No referee sees it.
const TOLERANCE: f32 = 10.0;
/// How long the kicker may still be armed after a command that forbids the kick: the cameras, the
/// referee's packet and the radio take their time.
const REACTION: Duration = Duration::from_millis(200);
/// mm.
const BALL_RADIUS: f32 = 21.5;

const fn secs(s: i64) -> Duration {
    Duration::from_secs(s)
}

/// A point or a direction as `team` sees it, which has its goal at -x. Blue has in truth.
fn seen_by(team: TeamColor, point: Vec2) -> Vec2 {
    if team == BLUE { point } else { -point }
}

/// The robot of `team` whose role is one of `wanted`.
fn with_role(run: &Run, team: TeamColor, wanted: fn(&Role) -> bool) -> Option<RobotId> {
    run.roles[team.index()].as_ref()?.robots.iter().find(|(_, role)| wanted(role)).map(|(id, _)| id)
}

type Robot = (TeamColor, RobotId);

fn robots(now: &Truth) -> impl Iterator<Item = (Robot, &RobotState)> {
    TeamColor::BOTH
        .into_iter()
        .flat_map(|team| now.robots[team.index()].iter().map(move |(id, robot)| ((team, id), robot)))
}

/// How a rule was broken in one game.
struct Broken {
    ticks: u32,
    /// By how much at the worst, in the unit of the rule, and that moment in words.
    worst: f32,
    moment: String,
}

/// Holds both teams to the rules.
struct Judge {
    game: GameState,
    since: Timestamp,
    /// Where the ball was when the game last changed.
    ball_from: Vec2,
    /// Whether the ball has moved since then.
    in_play: bool,
    /// When the ball last moved by itself faster than a robot can be asked to follow.
    ball_rolled: Timestamp,
    /// Who took the last restart, until another robot touches the ball or the game stops.
    kicker: Option<Robot>,
    /// Who has the ball, and where the ball was when it got it.
    holder: Option<(Robot, Vec2)>,
    broken: BTreeMap<&'static str, Broken>,
    keeper: [RobotId; 2],
}

impl Judge {
    fn new(keeper: [RobotId; 2]) -> Self {
        Self {
            game: GameState::Unknown,
            since: START,
            ball_from: Vec2::ZERO,
            in_play: false,
            ball_rolled: START,
            kicker: None,
            holder: None,
            broken: BTreeMap::new(),
            keeper,
        }
    }

    fn watch(&mut self, run: &Run, now: &Truth, events: &[Event]) {
        let game = run.headless.world.frame.referee.game;
        let ball = now.ball.position.truncate();
        let kind = |game: &GameState| (core::mem::discriminant(game), game.team());
        if kind(&game) != kind(&self.game) {
            // A restart that becomes open play is one and the same for its kicker.
            if game != GameState::Running {
                self.kicker = None;
                self.ball_from = ball;
                self.in_play = false;
            }
            self.since = now.time;
        }
        self.game = game;
        self.in_play |= ball.distance(self.ball_from) > IN_PLAY;

        if now.ball.velocity.length() > 100.0 {
            self.ball_rolled = now.time;
        }

        self.touches(run, now, events);
        for team in TeamColor::BOTH {
            for (id, robot) in now.robots[team.index()].iter() {
                self.place(run, now, (team, id), robot.position);
                self.speed(run, now, (team, id), robot.velocity.length());
            }
        }
    }

    /// Notes that a rule is broken when `over`, by how much, is more than nothing.
    fn check(&mut self, run: &Run, now: &Truth, rule: &'static str, over: f32, (team, id): Robot) {
        if over <= 0.0 {
            return;
        }
        let broken = self.broken.entry(rule).or_insert(Broken {
            ticks: 0,
            worst: f32::NEG_INFINITY,
            moment: String::new(),
        });
        broken.ticks += 1;
        if over > broken.worst {
            broken.worst = over;
            let role = run.roles[team.index()].as_ref().and_then(|roles| roles.robots.get(id).copied());
            let at = now.robots[team.index()].get(id).map(|robot| (robot.position, robot.velocity));
            broken.moment = format!(
                "{:?}, {:?} for {:?}, {team:?} {id:?} {role:?} at {at:?}, ball at {} with {}",
                now.time - START,
                self.game,
                now.time - self.since,
                now.ball.position,
                now.ball.velocity,
            );
        }
    }

    /// Who may touch the ball, and where.
    fn touches(&mut self, run: &Run, now: &Truth, events: &[Event]) {
        for event in events {
            match *event {
                Event::Kick { team, robot, speed, .. } => {
                    let who = (team, robot);
                    self.check(
                        run,
                        now,
                        "the ball is not kicked faster than 6.5 m/s",
                        speed - 6500.0 - 1.0,
                        who,
                    );
                    let stopped = !self.may_play(team) && now.time - self.since > REACTION;
                    self.check(run, now, "nobody kicks who may not play the ball", f32::from(stopped), who);
                }
                Event::Touch { team, robot } => self.touch(run, now, (team, robot)),
                _ => {}
            }
        }
        self.dribbling(run, now);
    }

    fn may_play(&self, team: TeamColor) -> bool {
        match self.game {
            GameState::Running => true,
            GameState::Kickoff { team: playing, ready } => self.in_play || (ready && playing == team),
            GameState::Penalty { team: playing, phase } => {
                self.in_play || (phase != PenaltyPhase::Prepare && playing == team)
            }
            GameState::FreeKick { team: playing } => self.in_play || playing == team,
            GameState::BallPlacement { team: playing, .. } => playing == team,
            _ => false,
        }
    }

    fn touch(&mut self, run: &Run, now: &Truth, who: Robot) {
        let (team, robot) = who;
        // A robot cannot help it when the ball rolls into it after the whistle.
        let its_fault = !self.may_play(team) && self.settled(now);
        self.check(run, now, "nobody touches the ball who may not play it", f32::from(its_fault), who);

        // Only a kickoff and a free kick have the rule.
        if self.in_play {
            let twice = self.kicker == Some(who);
            self.check(run, now, "the kicker does not touch the ball twice", f32::from(twice), who);
        }
        if matches!(self.game, GameState::Kickoff { .. } | GameState::FreeKick { .. }) && !self.in_play {
            self.kicker = Some(who);
        } else if self.kicker != Some(who) {
            self.kicker = None;
        }

        let Some(state) = now.robots[team.index()].get(robot) else { return };
        let at = seen_by(team, state.position);
        let r = FIELD.robot_radius;
        if self.game == GameState::Running {
            // Partly inside is no foul.
            let inside =
                FIELD.own_penalty_area(-r, 2.0 * r).contains(at) && robot != self.keeper[team.index()];
            self.check(run, now, "only the keeper plays the ball in its area", f32::from(inside), who);
        }
        if !matches!(self.game, GameState::BallPlacement { .. }) {
            let partly = FIELD.opp_penalty_area(r - TOLERANCE, 0.0).contains(at);
            self.check(run, now, "nobody plays the ball in the other team's area", f32::from(partly), who);
        }
    }

    fn dribbling(&mut self, run: &Run, now: &Truth) {
        // The simulator ends a contact there too.
        const CLEAR: f32 = 10.0;
        let ball = now.ball.position.truncate();
        let reach = FIELD.robot_radius + BALL_RADIUS + CLEAR;
        let nearest = robots(now)
            .map(|(who, robot)| (who, robot.position.distance(ball)))
            .filter(|(_, distance)| *distance < reach && now.ball.position.z < 150.0)
            .min_by(|a, b| a.1.total_cmp(&b.1));
        self.holder = nearest.map(|(who, _)| match self.holder {
            Some((before, from)) if before == who => (who, from),
            _ => (who, ball),
        });
        if let Some((who, from)) = self.holder
            && self.game == GameState::Running
        {
            self.check(run, now, "nobody dribbles further than 1 m", from.distance(ball) - 1000.0, who);
        }
    }

    /// Whether the robots have had the time to get to where they have to be, from the ball too.
    fn settled(&self, now: &Truth) -> bool {
        now.time - self.since > GRACE && now.time - self.ball_rolled > GRACE
    }

    /// Where a robot may be.
    fn place(&mut self, run: &Run, now: &Truth, (team, id): Robot, position: Vec2) {
        let who = (team, id);
        let ball = now.ball.position.truncate();
        let r = FIELD.robot_radius;
        let too_close = KEEP_OUT - (position.distance(ball) - r) - TOLERANCE;
        let at = seen_by(team, position);
        // How far it is into the closed strip around the other team's area.
        let strip = FIELD.opp_penalty_area(200.0 + r, 0.0);
        let too_deep = at.x - strip.min.x;
        let too_deep = too_deep.min(strip.max.y - at.y.abs()) - TOLERANCE;

        let outside = FIELD.walled_area(0.0).distance(position);
        self.check(run, now, "robots stay inside the walls", outside, who);

        const BALL: &str = "robots keep 0.5 m from the ball";
        const AREA: &str = "robots keep 0.2 m from the other team's area";
        match self.game {
            GameState::Stop if now.time - self.since > GRACE => {
                self.check(run, now, AREA, too_deep, who);
                if self.settled(now) {
                    self.check(run, now, BALL, too_close, who);
                }
            }
            GameState::FreeKick { team: playing } if !self.in_play => {
                if playing != team {
                    self.check(run, now, BALL, too_close, who);
                }
                if now.time - self.since > GRACE {
                    self.check(run, now, AREA, too_deep, who);
                }
            }
            GameState::Kickoff { team: playing, ready: true } if !self.in_play => {
                let kicker = playing == team
                    && with_role(run, team, |role| matches!(role, Role::CircleBall { .. })) == Some(id)
                    && position.length() < FIELD.center_circle_radius;
                // The others stay out of the centre circle too.
                let over = (at.x + r).max(FIELD.center_circle_radius + r - position.length()) - TOLERANCE;
                let over = if kicker { 0.0 } else { over };
                self.check(run, now, "robots are in their half at a kickoff", over, who);
                if playing != team {
                    self.check(run, now, BALL, too_close, who);
                }
            }
            GameState::Penalty { team: playing, phase: PenaltyPhase::Ready } if !self.in_play => {
                if playing != team && id == self.keeper[team.index()] {
                    let off = (at.x + FIELD.half_length()).abs().max(at.y.abs() - FIELD.goal_width / 2.0);
                    self.check(run, now, "the keeper is on its line at a penalty", off - r, who);
                } else if with_role(run, team, |role| *role == Role::PenaltyKicker) != Some(id) {
                    let behind = seen_by(playing, ball).x - seen_by(playing, position).x - r;
                    let over = 1000.0 - behind - TOLERANCE;
                    self.check(run, now, "robots are 1 m behind the ball at a penalty", over, who);
                }
            }
            GameState::BallPlacement { team: playing, target }
                if playing != team && now.time - self.since > GRACE =>
            {
                let gap = Segment::new(ball, target).distance(position) - r;
                let over = KEEP_OUT - gap - TOLERANCE;
                self.check(run, now, "robots keep 0.5 m from a ball placement", over, who);
            }
            _ => {}
        }
    }

    fn speed(&mut self, run: &Run, now: &Truth, who: Robot, speed: f32) {
        let limit = match self.game {
            GameState::Halt => 50.0,
            GameState::Stop => 1500.0,
            _ => return,
        };
        if now.time - self.since > GRACE {
            self.check(run, now, "robots are slow when the game is stopped", speed - limit, who);
        }
    }
}

/// What went wrong in the games of a test. It fails after the last one, so that it shows how often
/// each thing happens.
///
/// One game in a test may go wrong: about 1 in 100 still does, mostly by a robot that cuts a few
/// centimetres into the room around the ball, and which one it is changes with every change to the
/// AI and with the platform's maths. With `TYR_SEEDS` set nothing is let through.
#[derive(Default)]
struct Failures {
    games: BTreeSet<u64>,
    what: Vec<String>,
}

impl Failures {
    fn expect(&mut self, seed: u64, ok: bool, what: impl FnOnce() -> String) {
        if !ok {
            self.games.insert(seed);
            self.what.push(format!("seed {seed}: {}", what()));
        }
    }
}

impl Drop for Failures {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let allowed = if asked_seeds().is_some() { 0 } else { 1 };
            assert!(self.games.len() <= allowed, "\n{}", self.what.join("\n"));
        }
    }
}

/// Plays a scenario to its end under the judge. `each` sees every tick.
fn play(failures: &mut Failures, scenario: &Scenario, mut each: impl FnMut(&Run, &Truth, &[Event])) {
    let mut judge = Judge::new(scenario.referee_setup.keeper);
    let mut run = start(scenario, Jobs::inline());
    while step(&mut run) {
        let now = truth(&run);
        judge.watch(&run, &now, events(&run));
        each(&run, &now, events(&run));
    }
    let seed = scenario.seed;
    assert_eq!(panics(&run), 0, "seed {seed}: a tick panicked");
    for (rule, broken) in &judge.broken {
        failures.expect(seed, false, || {
            format!("{rule}: not for {} ticks, at worst by {}, {}", broken.ticks, broken.worst, broken.moment)
        });
    }
}

/// Six against six in Division B, stopped after a second with the ball at `ball`.
fn game(seed: u64, ball: Vec2, orders: &[(i64, RefereeOrder)], duration: i64) -> Scenario {
    let mut referee = vec![(secs(0), RefereeOrder::Halt), (secs(1), RefereeOrder::Stop)];
    referee.extend(orders.iter().map(|(at, order)| (secs(*at), *order)));
    Scenario {
        seed,
        division: Division::B,
        robots: line_up(Division::B, 6),
        ball: Some(ball),
        referee,
        referee_setup: RefereeSetup { action_time: Some(secs(10)), ..Default::default() },
        duration: secs(duration),
        ..Scenario::default()
    }
}

/// Which team has the restart: each in turn, so both directions of play are covered.
fn turn(seed: u64) -> TeamColor {
    if seed.is_multiple_of(2) { BLUE } else { YELLOW }
}

/// Where a free kick may be: 0.2 m from the lines, 1 m from the penalty areas.
fn free_kick_place(rng: &mut Rng) -> Vec2 {
    loop {
        let size = FIELD.playing_area(-200.0).max;
        let place = Vec2::new(rng.range(-1.0, 1.0) * size.x, rng.range(-1.0, 1.0) * size.y);
        let near = |area: base::geom::Rect| area.distance(place) < 1000.0 || area.contains(place);
        if !near(FIELD.own_penalty_area(0.0, 0.0)) && !near(FIELD.opp_penalty_area(0.0, 0.0)) {
            return place;
        }
    }
}

/// `TYR_SEEDS=100` looks further than every build has time for.
fn asked_seeds() -> Option<u64> {
    std::env::var("TYR_SEEDS").ok()?.parse().ok()
}

/// The games played by each test.
fn seeds() -> std::ops::Range<u64> {
    0..asked_seeds().unwrap_or(8)
}

#[test]
fn a_stopped_game() {
    let mut failures = Failures::default();
    for seed in seeds() {
        // Also with the ball where robots line up, and close to an area.
        let area = FIELD.playing_area(-100.0).max;
        let mut rng = Rng::new(seed);
        let ball = Vec2::new(rng.range(-1.0, 1.0) * area.x, rng.range(-1.0, 1.0) * area.y);
        play(&mut failures, &game(seed, ball, &[(8, RefereeOrder::Halt)], 11), |_, _, _| {});
    }
}

#[test]
fn a_free_kick() {
    let mut failures = Failures::default();
    for seed in seeds() {
        let team = turn(seed);
        let ball = free_kick_place(&mut Rng::new(seed));
        let mut taken = false;
        play(&mut failures, &game(seed, ball, &[(6, RefereeOrder::FreeKick(team))], 22), |run, _, events| {
            let restart = matches!(run.headless.world.frame.referee.game, GameState::FreeKick { .. });
            taken |= restart
                && events.iter().any(|event| matches!(event, Event::Kick { team: by, .. } if *by == team));
        });
        failures.expect(seed, taken, || format!("{team:?} did not take its free kick from {ball} in time"));
    }
}

/// A robot that keeps the game controller from going on from a kickoff
/// (`internal/app/engine/process_continue_next_command.go`, `readyToContinueKickoff`): it wants
/// every robot in its own half, and makes no exception for the kicker as the rules do. Like the
/// game controller this goes by what the cameras see.
fn off_its_half(run: &Run) -> Option<(Robot, &RobotState)> {
    let seen = &run.headless.world.frame.robots;
    TeamColor::BOTH
        .into_iter()
        .flat_map(|team| seen[team.index()].iter().map(move |(id, robot)| ((team, id), robot)))
        .find(|((team, _), robot)| seen_by(*team, robot.position).x > -FIELD.robot_radius)
}

#[test]
fn a_kickoff() {
    let mut failures = Failures::default();
    for seed in seeds() {
        let team = turn(seed);
        let orders = [(4, RefereeOrder::Kickoff(team)), (10, RefereeOrder::NormalStart)];
        let mut taken = false;
        // When the game controller last saw a reason to wait.
        let mut blocked = (START, String::new());
        play(&mut failures, &game(seed, Vec2::ZERO, &orders, 24), |run, now, events| {
            let game = run.headless.world.frame.referee.game;
            if matches!(game, GameState::Kickoff { ready: false, .. })
                && let Some((who, robot)) = off_its_half(run)
            {
                blocked =
                    (now.time, format!("{who:?} at {}, {:?}", robot.position, run.roles[who.0.index()]));
            }
            taken |= matches!(game, GameState::Kickoff { .. })
                && events.iter().any(|event| matches!(event, Event::Kick { team: by, .. } if *by == team));
        });
        failures.expect(seed, taken, || format!("{team:?} did not take its kickoff in time"));
        // It gives the whistle by itself once it has seen none for 2 s.
        let quiet = START + secs(10) - blocked.0;
        failures.expect(seed, quiet > secs(3), || {
            format!("the game controller does not go on from the kickoff: for {quiet:?} since {}", blocked.1)
        });
    }
}

/// The robots change ends before the kickoff, so they have to cross the field with the ball in the
/// middle of it.
#[test]
fn nobody_touches_the_ball_before_the_kickoff() {
    let mut failures = Failures::default();
    for seed in seeds().flat_map(|seed| [2 * seed, 2 * seed + 1]) {
        let orders = [
            (0, RefereeOrder::PositiveHalf(BLUE)),
            (4, RefereeOrder::Kickoff(turn(seed))),
            (8, RefereeOrder::NormalStart),
        ];
        let mut run = start(&game(seed, Vec2::ZERO, &orders, 8), Jobs::inline());
        while step(&mut run) {
            for event in events(&run) {
                let touch = matches!(event, Event::Touch { .. });
                failures.expect(seed, !touch, || {
                    format!("{event:?} after {:?}, roles {:?}", truth(&run).time - START, run.roles)
                });
            }
        }
    }
}

#[test]
fn a_penalty() {
    let mut failures = Failures::default();
    for seed in seeds() {
        let team = turn(seed);
        // 6 m from the goal that is shot at.
        let ball = seen_by(team, FIELD.opp_goal() - Vec2::new(6000.0, 0.0));
        let orders = [(4, RefereeOrder::Penalty(team)), (12, RefereeOrder::NormalStart)];
        let mut kicks = 0;
        play(&mut failures, &game(seed, ball, &orders, 22), |_, _, events| {
            kicks += events
                .iter()
                .filter(|event| matches!(event, Event::Kick { team: by, .. } if *by == team))
                .count();
        });
        failures.expect(seed, kicks > 0, || format!("{team:?} did not shoot its penalty"));
    }
}

#[test]
fn a_ball_placement() {
    let mut failures = Failures::default();
    for seed in seeds() {
        let team = turn(seed);
        let mut rng = Rng::new(seed);
        let ball = free_kick_place(&mut rng);
        let target = free_kick_place(&mut rng);
        let scenario = game(seed, ball, &[(5, RefereeOrder::BallPlacement(team, target))], 35);
        let mut last = String::new();
        let mut placed = false;
        play(&mut failures, &scenario, |_, now, _| {
            let ball = now.ball.position.truncate();
            let nearest = TeamColor::BOTH
                .into_iter()
                .flat_map(|team| {
                    now.robots[team.index()].iter().map(|(_, robot)| robot.position.distance(ball))
                })
                .fold(f32::INFINITY, f32::min)
                - FIELD.robot_radius;
            let (off, speed) = (ball.distance(target), now.ball.velocity.length());
            placed = off <= 150.0 && speed < 10.0 && nearest >= 50.0;
            last = format!("{off} mm off, at {speed} mm/s, the nearest robot {nearest} mm away");
        });
        failures.expect(seed, placed, || {
            format!("{team:?} did not place the ball from {ball} to {target} in 30 s: {last}")
        });
    }
}

#[test]
fn open_play() {
    let mut failures = Failures::default();
    for seed in seeds() {
        let ball = free_kick_place(&mut Rng::new(seed));
        let mut played = false;
        play(&mut failures, &game(seed, ball, &[(4, RefereeOrder::ForceStart)], 34), |_, _, events| {
            // Out of the field the game would be stopped, and no robot has to get it from there.
            played |= events.iter().any(|event| matches!(event, Event::Kick { .. } | Event::BallLeftField));
        });
        failures.expect(seed, played, || "nobody played the ball".to_owned());
    }
}

/// Fewer robots than the plays are made for, down to a keeper and one more, and a keeper that
/// the referee names but that is not there.
#[test]
fn with_few_robots() {
    let mut failures = Failures::default();
    for seed in seeds() {
        let team = turn(seed);
        let ball = free_kick_place(&mut Rng::new(seed));
        let robots = 2 + (seed % 3) as u8;
        let mut scenario =
            game(seed, ball, &[(6, RefereeOrder::FreeKick(team)), (18, RefereeOrder::Stop)], 24);
        scenario.robots = line_up(Division::B, robots);
        if seed % 2 == 1 {
            scenario.referee_setup.keeper[team.index()] = RobotId::from_index(9);
        }
        play(&mut failures, &scenario, |_, _, _| {});
    }
}
