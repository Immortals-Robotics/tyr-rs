//! Going round a ball at rest until the robot is behind it, then kicking: for kickoffs, free
//! kicks and ball placement, where nothing may disturb the ball before the kick.

use base::math::{PI, TAU};
use base::msg::Kick;
use base::{Angle, Duration, Record, Timestamp, Vec2};
use config::Config as ConfigDerive;
use record::item::Align;
use record::{Color, draw};

use crate::ctx::{Ctx, Me};
use crate::order::Order;
use crate::skills;

#[derive(ConfigDerive, Clone, Copy, PartialEq, Debug)]
pub struct Cfg {
    /// Closer to the ball than this the robot slows down
    #[config(default = 600.0, unit = "mm", range = 200.0..=3000.0, step = 10.0)]
    pub slow_distance: f32,
    /// Closer to the ball than this the robot starts going round it
    #[config(default = 160.0, unit = "mm", range = 120.0..=1000.0, step = 5.0)]
    pub circle_distance: f32,
    /// For how long the robot has to be that close
    #[config(default = Duration::from_millis(50), range = Duration::ZERO..=Duration::from_secs(1))]
    pub circle_hold: Duration,
    /// Distance from the ball to the robot's centre while going round it
    #[config(default = 140.0, unit = "mm", range = 115.0..=1000.0, step = 5.0)]
    pub radius: f32,
    /// The robot kicks once it is this well behind the ball, and faces the kick's direction
    /// this well
    #[config(default = Angle::from_deg(4.0), range = 0.5..=30.0, step = 0.5)]
    pub kick_angle: Angle,
    /// For how long the robot has to be that well behind it
    #[config(default = Duration::from_millis(30), range = Duration::ZERO..=Duration::from_secs(1))]
    pub kick_hold: Duration,
    /// The robot goes back a step when it is this many times farther away than the step
    /// allows
    #[config(default = 1.2, range = 1.0..=3.0, step = 0.05)]
    pub hysteresis: f32,
}

#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(C)]
pub struct State {
    phase: Phase,
    /// Since when the condition for the next phase has held.
    ready_since: Option<Timestamp>,
    /// The way round the ball the robot has taken.
    way: Option<Way>,
    /// Since when the robot is in its place behind the ball, or drives in from there.
    in_place_since: Option<Timestamp>,
}

#[derive(Record, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[repr(u8)]
enum Phase {
    /// Drive to the ball at full speed.
    #[default]
    Approach,
    /// Slowly up to the circle.
    Close,
    /// Round the ball, then wait behind it for the kick.
    Circle,
    /// Into the ball.
    Kick,
}

/// Seen from above.
#[derive(Record, Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
enum Way {
    Clockwise,
    CounterClockwise,
}

/// The biggest step round the ball the robot is sent ahead. A target this far round, on the
/// tangent, keeps the way there outside the circle.
const STEP: f32 = PI / 6.0;
/// With less than this left to go round, the shorter way is clear and the robot takes it.
/// With more, it keeps to the way it has taken.
const CLEARLY_SHORTER: f32 = PI - PI / 6.0;

/// `away_from` is the direction from the kick's target to the ball: the side of the ball the
/// robot ends up on. With `Kick::None` the robot gets into place and waits.
pub fn tick(ctx: &Ctx<'_>, me: &Me, away_from: Angle, kick: Kick, state: &mut State, order: &mut Order) {
    let cfg = &ctx.cfg.tactics.circle_ball;
    let profiles = &ctx.cfg.profiles;
    let ball = ctx.ball_pos();
    let from_ball = me.position - ball;
    // Where the robot is round the ball, measured from where it should be.
    let offset = Angle::from_vec(from_ball) - away_from;
    // How far it still has to turn to face the kick's direction.
    let turn = me.angle.distance(away_from.opposite());

    // More than one phase can pass in a tick. The bound is there for a configuration whose
    // distances contradict each other.
    for _ in 0..4 {
        if !advance(cfg, ctx.now, from_ball.length(), offset, turn, kick, state) {
            break;
        }
    }

    order.look_at(me, ball);
    match state.phase {
        Phase::Approach => {
            // Brake for a point that the robot passes at the speed it can still lose, with
            // the calm profile, before it is at the circle.
            let braking = cfg.slow_distance - cfg.radius;
            let softer = (profiles.calm.accel / profiles.normal.accel).min(1.0);
            let stop = cfg.slow_distance - braking * softer;
            order.go(ball + from_ball.normalize_or_zero() * stop, profiles.normal);
        }
        Phase::Close => {
            order.go(ball + from_ball.normalize_or(away_from.to_vec()) * cfg.radius, profiles.calm);
        }
        Phase::Circle => {
            let target = ball + next_on_circle(cfg.radius, away_from, offset, &mut state.way);
            order.go(target, profiles.slow);
            if offset.abs_rad() < STEP {
                order.face = away_from.opposite();
            }
        }
        Phase::Kick => skills::kick::circle_kick(ctx, away_from, kick, order),
    }
    draw::text(
        me.position + Vec2::new(0.0, 300.0),
        100.0,
        Align::BottomCenter,
        Color::GRAY,
        format_args!("{:?}", state.phase),
    );
}

/// A robot that drives in to kick goes back to circling when it is this far to the side of the
/// line through the ball, mm. The ball would then miss the kicker.
///
/// Not an angle round the ball: close to it, the cameras' error alone makes a big one, and the
/// kick would be called off just when the robot can no longer stop.
const KICK_OFF_LINE: f32 = 35.0;
/// It also does when it faces this many times farther away from the kick's direction than it
/// may at the start.
const KICK_TURNED_AWAY: f32 = 2.0;
/// How long a robot in its place gets to turn. After that it may face farther away from the
/// kick's direction every second, by as much as it may at the start, up to so many times that:
/// one that cannot do better still kicks, and a poor kick is worth more than none.
const TURN_TIME: Duration = Duration::from_secs(1);
const MOST_TURNED_AWAY: f32 = 4.0;

/// Goes to the next phase if it is time to. False when the phase stays.
fn advance(
    cfg: &Cfg,
    now: Timestamp,
    distance: f32,
    offset: Angle,
    turn: f32,
    kick: Kick,
    state: &mut State,
) -> bool {
    let left = |limit: f32| distance > limit * cfg.hysteresis;
    let in_place = offset.abs_rad() < cfg.kick_angle.abs_rad();
    state.in_place_since = match state.phase {
        Phase::Circle if in_place && kick != Kick::None => state.in_place_since.or(Some(now)),
        Phase::Kick => state.in_place_since,
        _ => None,
    };
    let waited = state.in_place_since.map_or(Duration::ZERO, |since| now - since - TURN_TIME);
    let may_turn_away = cfg.kick_angle.abs_rad() * (1.0 + waited.as_secs_f32()).clamp(1.0, MOST_TURNED_AWAY);
    // What throws the robot back, what lets it go on, and how long that has to hold.
    let (back, ready, hold) = match state.phase {
        Phase::Approach => (None, distance < cfg.slow_distance, Duration::ZERO),
        Phase::Close => (
            left(cfg.slow_distance).then_some(Phase::Approach),
            distance < cfg.circle_distance,
            cfg.circle_hold,
        ),
        Phase::Circle => (
            left(cfg.circle_distance).then_some(Phase::Close),
            // The ball leaves in the direction the robot faces, and a robot turns more slowly
            // than it is told to.
            kick != Kick::None && in_place && turn < may_turn_away,
            cfg.kick_hold,
        ),
        Phase::Kick if left(cfg.radius) => (Some(Phase::Close), false, Duration::ZERO),
        // The kick was called off, or is wanted in another direction now: driving on would
        // push the ball where nobody chose.
        Phase::Kick => {
            let off_line = offset.cos() < 0.0 || distance * offset.sin().abs() > KICK_OFF_LINE;
            let turned_away = turn > KICK_TURNED_AWAY * may_turn_away;
            ((kick == Kick::None || off_line || turned_away).then_some(Phase::Circle), false, Duration::ZERO)
        }
    };
    let next = if back.is_some() {
        back
    } else if ready {
        let since = *state.ready_since.get_or_insert(now);
        (now - since >= hold).then_some(match state.phase {
            Phase::Approach => Phase::Close,
            Phase::Close => Phase::Circle,
            Phase::Circle | Phase::Kick => Phase::Kick,
        })
    } else {
        state.ready_since = None;
        None
    };
    if let Some(next) = next {
        let in_place_since = state.in_place_since.filter(|_| next == Phase::Kick);
        *state = State { phase: next, ready_since: None, way: None, in_place_since };
    }
    next.is_some()
}

/// Where to drive next, relative to the ball, to get round it to `away_from`. The robot is
/// `offset` away from there.
fn next_on_circle(radius: f32, away_from: Angle, offset: Angle, way: &mut Option<Way>) -> Vec2 {
    let shorter = if offset.rad() > 0.0 { Way::Clockwise } else { Way::CounterClockwise };
    let chosen = way.filter(|_| offset.abs_rad() > CLEARLY_SHORTER).unwrap_or(shorter);
    *way = Some(chosen);
    // What is left to turn, at a little over half a turn when the robot keeps to its way.
    let left = if chosen == shorter { offset.abs_rad() } else { TAU - offset.abs_rad() };
    let step = left.min(STEP);
    let ahead = match chosen {
        Way::Clockwise => left - step,
        Way::CounterClockwise => step - left,
    };
    (away_from + Angle::from_rad(ahead)).to_vec() * (radius / Angle::from_rad(step).cos())
}

#[cfg(test)]
mod tests {
    use base::geom::Segment;
    use base::msg::RobotState;
    use base::rng::Rng;
    use nav::Request;
    use nav::traj::{Path, bang_bang};

    use super::*;
    use crate::testing::{Scene, US, id};

    const SHOT: Kick = Kick::Flat { speed: 3000.0 };
    const DT: Duration = Duration::from_millis(10);

    /// Ticks a scene in which robot 1 moves as if it followed its orders at once.
    struct Run {
        scene: Scene,
        state: State,
        away_from: Angle,
        kick: Kick,
    }

    impl Run {
        fn new(position: Vec2, away_from: Angle, kick: Kick) -> Self {
            let mut scene = Scene::new();
            scene.us(1, position.x, position.y);
            Self { scene, state: State::default(), away_from, kick }
        }

        fn position(&self) -> Vec2 {
            self.scene.me(1).position
        }

        fn robot(&mut self) -> &mut RobotState {
            self.scene.world.robots[US.index()].get_mut(id(1)).unwrap()
        }

        /// One tick and the way to go. The robot does not move.
        fn tick(&mut self) -> Order {
            let me = self.scene.me(1);
            let mut order = Order::new(&me);
            tick(&self.scene.ctx(), &me, self.away_from, self.kick, &mut self.state, &mut order);
            self.scene.world.time += DT;
            order
        }

        fn step(&mut self) -> Order {
            let order = self.tick();
            let Request::Move(drive) = order.drive else { panic!("{order:?}") };
            let me = self.scene.me(1);
            let way = bang_bang(me.position, me.commanded, drive.target, drive.profile);
            let next = way.pos(DT.as_secs_f32());
            self.scene.us(1, next.x, next.y).angle = order.face;
            self.scene.commanded[1] = way.vel(DT.as_secs_f32());
            order
        }
    }

    #[test]
    fn the_robot_gets_behind_the_ball_without_touching_it_and_kicks() {
        let mut rng = Rng::new(1);
        for case in 0..60 {
            let start = Angle::from_rad(rng.range(-PI, PI)).to_vec() * rng.range(200.0, 4000.0);
            let away_from = Angle::from_rad(rng.range(-PI, PI));
            // Until the kick is allowed the robot waits in place.
            let mut run = Run::new(start, away_from, Kick::None);
            for _ in 0..1000 {
                assert_eq!(run.step().kick, Kick::None);
                // Robot and ball touch at the sides at 111 mm.
                let distance = run.position().length();
                assert!(distance > 112.0, "case {case}: {distance} mm from the ball");
            }
            let round = Angle::from_vec(run.position()).distance(away_from);
            assert!(round < 0.07, "case {case}: {round} rad from behind the ball");
            run.kick = SHOT;
            let armed = (0..20).any(|_| {
                let order = run.step();
                assert!(order.kick == Kick::None || order.face.distance(away_from.opposite()) < 1e-3);
                order.kick == SHOT
            });
            assert!(armed, "case {case}: no kick from behind the ball");
        }
    }

    #[test]
    fn the_shorter_way_round_and_no_going_back() {
        for (degrees, sign) in [(100.0, -1.0), (-100.0, 1.0), (175.0, -1.0), (-175.0, 1.0)] {
            let mut run = Run::new(Angle::from_deg(degrees).to_vec() * 140.0, Angle::ZERO, SHOT);
            let mut last = Angle::from_deg(degrees);
            while run.state.phase != Phase::Kick {
                run.step();
                let now = Angle::from_vec(run.position());
                assert!((now - last).rad() * sign > -1e-3, "from {degrees}: back from {last} to {now}");
                last = now;
                assert!(
                    run.scene.world.time < Timestamp::ZERO + Duration::from_secs(30),
                    "from {degrees}: never behind the ball"
                );
            }
        }
    }

    #[test]
    fn opposite_the_goal_noise_does_not_change_the_way() {
        let mut run = Run::new(Vec2::new(-140.0, 1.0), Angle::ZERO, SHOT);
        run.state.phase = Phase::Circle;
        let mut side = None;
        for tick in 0..100 {
            // Seen now on one side of the ball, now on the other.
            run.scene.us(1, -140.0, if tick % 2 == 0 { 3.0 } else { -3.0 });
            let target = run.tick().target().unwrap();
            let up = target.y > 0.0;
            assert_eq!(*side.get_or_insert(up), up, "tick {tick}: the robot turned round");
        }
    }

    #[test]
    fn the_way_round_stays_outside_the_circle() {
        for degrees in -179..180 {
            let offset = Angle::from_deg(degrees as f32);
            let from = offset.to_vec() * 140.0;
            let to = next_on_circle(140.0, Angle::ZERO, offset, &mut None);
            assert!(Segment::new(from, to).distance(Vec2::ZERO) > 139.9, "from {degrees} degrees");
            let mirrored = next_on_circle(140.0, Angle::ZERO, -offset, &mut None);
            assert!(mirrored.distance(to * Vec2::new(1.0, -1.0)) < 0.01, "from {degrees} degrees");
        }
    }

    #[test]
    fn a_kick_that_is_called_off_does_not_touch_the_ball() {
        let mut run = Run::new(Vec2::new(140.0, 0.0), Angle::ZERO, SHOT);
        while run.state.phase != Phase::Kick {
            run.step();
        }
        run.kick = Kick::None;
        for _ in 0..100 {
            let order = run.step();
            assert_eq!(order.kick, Kick::None);
            assert!(run.position().length() > 112.0, "the robot pushes the ball");
        }
    }

    #[test]
    fn the_robot_goes_round_no_faster_than_it_can_hold_the_circle() {
        for degrees in [180.0, 170.0, 120.0, 90.0] {
            let mut run = Run::new(Angle::from_deg(degrees).to_vec() * 140.0, Angle::ZERO, Kick::None);
            for _ in 0..500 {
                run.step();
                let speed = run.scene.commanded[1].length();
                let needed = speed * speed / run.position().length();
                let gentle = run.scene.cfg.profiles.calm.accel;
                assert!(needed < gentle, "from {degrees}: {speed} mm/s needs {needed} mm/s² to the ball");
            }
            let round = Angle::from_vec(run.position()).distance(Angle::ZERO);
            assert!(round < 0.07, "from {degrees}: {round} rad from behind the ball");
        }
    }

    #[test]
    fn a_robot_that_is_always_a_little_off_still_kicks() {
        for (degrees, kicks) in [(6.0, true), (30.0, false)] {
            let mut run = Run::new(Vec2::new(140.0, 0.0), Angle::ZERO, SHOT);
            let kicked = (0..1000).any(|_| {
                let order = run.step();
                run.robot().angle = order.face + Angle::from_deg(degrees);
                order.kick == SHOT
            });
            assert_eq!(kicked, kicks, "{degrees} degrees off");
        }
    }

    #[test]
    fn the_robot_faces_the_target_before_it_drives_in() {
        // It is in its place, but has not turned yet.
        let mut run = Run::new(Vec2::new(140.0, 0.0), Angle::ZERO, SHOT);
        run.state.phase = Phase::Circle;
        let allowed = run.scene.cfg.tactics.circle_ball.kick_angle.abs_rad();
        let mut kicked = false;
        // All of it within the time a robot gets to turn.
        for degrees in (0..=60).rev().step_by(2) {
            run.scene.us(1, 140.0, 0.0).angle = Angle::from_deg(180.0 + degrees as f32);
            for _ in 0..3 {
                let order = run.tick();
                assert_eq!(order.face, Angle::from_deg(180.0), "it turns to the target");
                let still = Vec2::new(140.0, 0.0);
                let facing = (degrees as f32).to_radians() < allowed;
                assert!(facing || order.kick == Kick::None, "kicks {degrees} degrees off");
                assert!(facing || order.target().unwrap().distance(still) < 1.0, "{degrees} degrees off");
                kicked |= order.kick == SHOT;
            }
        }
        assert!(kicked);

        // Turned away by a push, it does not kick either.
        run.scene.us(1, 130.0, 0.0).angle = Angle::from_deg(150.0);
        assert_eq!(run.tick().kick, Kick::None);
    }

    #[test]
    fn a_kick_in_another_direction_starts_with_going_round_again() {
        // The target of a free kick is a team mate or a zone, and can change in the last
        // moment. The role stays the same, so nothing else restarts the circling.
        let mut run = Run::new(Vec2::new(140.0, 0.0), Angle::ZERO, SHOT);
        while run.state.phase != Phase::Kick {
            run.step();
        }
        run.away_from = Angle::from_deg(60.0);
        let mut kicked_from = None;
        for _ in 0..300 {
            let order = run.step();
            let bearing = Angle::from_vec(run.position());
            // Not through the ball on the way round.
            assert!(run.position().length() > 112.0, "the robot pushes the ball at {bearing}");
            if order.kick != Kick::None {
                kicked_from = Some(bearing);
                break;
            }
        }
        let bearing = kicked_from.unwrap_or_default();
        // The kick is given up beyond this, so it is the most a kick can be off the line.
        let off_line = run.position().length() * bearing.distance(run.away_from);
        assert!(off_line <= KICK_OFF_LINE * 1.05, "kicking from {bearing}");
        assert!(kicked_from.is_some(), "the robot never got to kick: {:?}", run.state);
    }
}
