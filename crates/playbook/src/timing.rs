//! When everything in a play happens, for a person who draws one: an estimate of what
//! `soccer::script` does with robots that all stand ready.

use base::msg::{BallModel, BallState};
use base::{Duration, Vec2, Vec3, ball};

use crate::{MAX_RUNNERS, Pass, Play, Runner, pass};

/// What the timing depends on besides the play.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Pace {
    /// The top speed of a runner, mm/s, and its acceleration, mm/s².
    pub speed: f32,
    pub accel: f32,
    /// From the order to kick until the ball leaves.
    pub kicker_delay: Duration,
    pub ball: BallModel,
}

/// A play from the moment at which the first runner sets off. Times count from there.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Timing {
    pub pass: Pass,
    /// The ball leaves.
    pub kick: Duration,
    /// The ball is at its target.
    pub arrival: Duration,
    /// When each runner sets off and when it arrives, for as many as the play has.
    pub runs: [(Duration, Duration); MAX_RUNNERS],
    ball: BallState,
    pace: Pace,
}

/// Times `play` for a ball at `from`, both on the same side of the field.
pub fn timing(play: &Play, from: Vec2, pace: &Pace) -> Timing {
    let pass = pass(&pace.ball, from, &play.ball);
    // From the order to kick until the ball is there.
    let kick_time = pace.kicker_delay + pass.time;
    let mut times = [Duration::ZERO; MAX_RUNNERS];
    times.iter_mut().zip(&play.runners).for_each(|(time, runner)| *time = run_time(runner, pace));
    // How long before the order it has to set off.
    let ahead = |(runner, time): (&Runner, &Duration)| *time + runner.early - kick_time;
    let needed = play.runners.iter().zip(&times).filter(|(runner, _)| !runner.optional);
    let order = needed.map(ahead).fold(Duration::ZERO, Duration::max);

    let mut runs = [(Duration::ZERO, Duration::ZERO); MAX_RUNNERS];
    for ((run, runner), time) in runs.iter_mut().zip(&play.runners).zip(&times) {
        // One with a short way still waits after the order to kick, to arrive with the ball.
        let start = (order - ahead((runner, time))).max(Duration::ZERO);
        *run = (start, start + *time);
    }
    let kick = order + pace.kicker_delay;
    let ball = BallState { position: from.extend(0.0), velocity: pass.velocity, ..BallState::default() };
    Timing { pass, kick, arrival: kick + pass.time, runs, ball, pace: *pace }
}

impl Timing {
    /// Where the ball is at `time`.
    pub fn ball(&self, time: Duration) -> Vec3 {
        ball::predict(&self.ball, &self.pace.ball, time - self.kick).position
    }

    /// Where the runner in `slot` is at `time`.
    pub fn runner(&self, slot: usize, runner: &Runner, time: Duration) -> Vec2 {
        let mut left = (time - self.runs[slot].0).max(Duration::ZERO).as_secs_f32();
        for (from, to) in legs(runner) {
            let length = from.distance(to);
            let duration = leg_time(length, &self.pace);
            if left < duration {
                return from.lerp(to, leg_distance(length, left, &self.pace) / length);
            }
            left -= duration;
        }
        runner.end()
    }
}

fn legs(runner: &Runner) -> impl Iterator<Item = (Vec2, Vec2)> + '_ {
    runner.points().zip(runner.points().skip(1))
}

/// From rest to rest on every leg, as `soccer::script` reckons.
pub fn run_time(runner: &Runner, pace: &Pace) -> Duration {
    Duration::from_secs_f32(legs(runner).map(|(from, to)| leg_time(from.distance(to), pace)).sum())
}

/// How long a robot takes for a straight way from rest to rest, in seconds.
fn leg_time(length: f32, pace: &Pace) -> f32 {
    let (speed, accel) = limits(pace);
    let to_speed = speed / accel;
    if length >= speed * to_speed { length / speed + to_speed } else { 2.0 * (length / accel).sqrt() }
}

/// How far it has come after `seconds`.
fn leg_distance(length: f32, seconds: f32, pace: &Pace) -> f32 {
    let (speed, accel) = limits(pace);
    let duration = leg_time(length, pace);
    let speeding_up = (speed / accel).min(0.5 * duration);
    let ramp = |t: f32| 0.5 * accel * t * t;
    if seconds <= speeding_up {
        ramp(seconds)
    } else if seconds < duration - speeding_up {
        ramp(speeding_up) + accel * speeding_up * (seconds - speeding_up)
    } else {
        length - ramp((duration - seconds).max(0.0))
    }
}

/// Never zero, so that every run has an end.
fn limits(pace: &Pace) -> (f32, f32) {
    (pace.speed.max(1.0), pace.accel.max(1.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Ball;

    fn pace() -> Pace {
        let kicker_delay = Duration::from_millis(200);
        Pace { speed: 3000.0, accel: 3000.0, kicker_delay, ball: BallModel::default() }
    }

    const FROM: Vec2 = Vec2::new(3000.0, 3500.0);

    fn runner(points: &[[f32; 2]], optional: bool) -> Runner {
        let mut points = points.iter().map(|point| Vec2::from_array(*point));
        Runner { start: points.next().unwrap(), run: points.collect(), optional, ..Runner::default() }
    }

    fn play(runners: &[Runner]) -> Play {
        let ball = Ball { target: Vec2::new(3500.0, -500.0), ..Ball::default() };
        Play { ball, runners: runners.iter().copied().collect(), ..Play::default() }
    }

    #[test]
    fn a_leg_takes_as_long_as_the_limits_allow() {
        // One second and 1.5 m to get to 3 m/s, and the same to stop.
        assert!((leg_time(3000.0, &pace()) - 2.0).abs() < 1e-5);
        assert!((leg_time(6000.0, &pace()) - 3.0).abs() < 1e-5);
        assert!((leg_time(750.0, &pace()) - 1.0).abs() < 1e-5);
        assert_eq!(leg_time(0.0, &pace()), 0.0);
        for (seconds, distance) in [(0.0, 0.0), (1.0, 1500.0), (2.0, 4500.0), (3.0, 6000.0)] {
            assert!((leg_distance(6000.0, seconds, &pace()) - distance).abs() < 0.01, "{seconds}");
        }
    }

    #[test]
    fn runners_arrive_with_the_ball() {
        let long = runner(&[[-3000.0, 0.0], [3000.0, 0.0]], false);
        let short = runner(&[[1000.0, -1000.0], [2500.0, -1000.0]], false);
        let mut early = short;
        early.early = Duration::from_millis(300);
        // One that has less far to go than the ball.
        let shortest = runner(&[[3000.0, -1000.0], [3300.0, -1000.0]], false);
        let timing = timing(&play(&[long, short, early, shortest]), FROM, &pace());
        let after = |slot: usize| (timing.arrival - timing.runs[slot].1).as_secs_f32();
        assert_eq!(timing.runs[0].0, Duration::ZERO, "the longest run sets the pace");
        assert!(after(0).abs() < 1e-3 && after(1).abs() < 1e-3, "{timing:?}");
        assert!((after(2) - 0.3).abs() < 1e-3, "{timing:?}");
        assert!(after(3).abs() < 1e-3 && timing.runs[3].0 > timing.kick, "{timing:?}");
        let there = timing.ball(timing.arrival).truncate().distance(Vec2::new(3500.0, -500.0));
        assert!(there < 5.0, "{there}");
        assert_eq!(timing.ball(Duration::ZERO).truncate(), FROM);
    }

    #[test]
    fn nobody_waits_for_an_optional_runner() {
        let long = runner(&[[-3000.0, 0.0], [3000.0, 0.0]], true);
        let timing = timing(&play(&[long]), FROM, &pace());
        assert_eq!(timing.kick, pace().kicker_delay);
        assert!(timing.runs[0].0 == Duration::ZERO && timing.runs[0].1 > timing.arrival);
    }

    #[test]
    fn a_runner_is_always_on_its_way() {
        let runner = runner(&[[0.0, 0.0], [2000.0, 0.0], [2000.0, 1000.0], [2000.0, 1000.0]], false);
        let timing = timing(&play(&[runner]), FROM, &pace());
        let at = |time| timing.runner(0, &runner, time);
        let (start, end) = timing.runs[0];
        let mut before = at(start);
        assert_eq!((before, at(end)), (runner.start, runner.end()));
        let steps = 200;
        for i in 1..=steps {
            let now = at(start + (end - start) * (f64::from(i) / f64::from(steps)));
            // Never faster than it can.
            assert!(now.distance(before) <= pace().speed * (end - start).as_secs_f32() / steps as f32 + 0.1);
            before = now;
        }
    }
}
