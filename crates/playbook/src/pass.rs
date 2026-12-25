//! How a play's kick is taken from where the ball is.

use base::ball::{self, GRAVITY};
use base::msg::{BallModel, BallState, Kick};
use base::{Duration, Vec2, Vec3};

use crate::{Ball, Lift};

/// The rules allow no faster kick, mm/s.
pub const MAX_BALL_SPEED: f32 = 6500.0;

/// A kick and when it gets there.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Pass {
    pub kick: Kick,
    /// How the ball leaves.
    pub velocity: Vec3,
    /// From the kick until the ball is at the target, or as near to it as it gets.
    pub time: Duration,
    /// How near to the target the ball gets, mm. More than a few only for a target that is too far.
    pub miss: f32,
    /// Where a chip first bounces.
    pub bounce: Option<Vec2>,
}

/// The kick that sends the ball from `from` as `ball` says, by the ball model. A chip is taken to
/// leave at 45 degrees, which is also what the simulator is sent.
pub fn pass(model: &BallModel, from: Vec2, ball: &Ball) -> Pass {
    let way = ball.target - from;
    let (distance, direction) = (way.length(), way.normalize_or_zero());
    let state = |flat: f32, up: f32| BallState {
        position: from.extend(0.0),
        velocity: Vec3::new(direction.x * flat, direction.y * flat, up),
        ..BallState::default()
    };
    // Any height counts: where a chip comes down is up to whoever drew the play.
    let arrival = |kicked: &BallState| ball::closest_point_on_path(kicked, model, ball.target, f32::INFINITY);
    let (kick, kicked) = match ball.lift {
        Lift::Flat => {
            let fast_enough = |speed: f32| {
                let kicked = state(speed, 0.0);
                let there = arrival(&kicked);
                let left = ball::predict(&kicked, model, there.after).velocity.length();
                there.position.distance(ball.target) < 1.0 && left >= ball.speed
            };
            // The speed at the target grows with that of the kick, so halving finds it: to a
            // millimetre per second.
            let (mut low, mut high) = (0.0, MAX_BALL_SPEED);
            for _ in 0..14 {
                let middle = 0.5 * (low + high);
                *(if fast_enough(middle) { &mut high } else { &mut low }) = middle;
            }
            (Kick::Flat { speed: high }, state(high, 0.0))
        }
        Lift::Chip => {
            let farthest = MAX_BALL_SPEED * MAX_BALL_SPEED / GRAVITY;
            let distance = (ball.flight * distance).min(farthest);
            let part = (0.5 * distance * GRAVITY).sqrt();
            (Kick::Chip { distance }, state(part, part))
        }
    };
    let there = arrival(&kicked);
    Pass {
        kick,
        velocity: kicked.velocity,
        time: there.after,
        miss: there.position.distance(ball.target),
        bounce: ball::next_touchdown(&kicked, model).map(|touchdown| touchdown.position),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FROM: Vec2 = Vec2::new(1000.0, 3000.0);

    fn pass_of(ball: Ball) -> Pass {
        pass(&BallModel::default(), FROM, &ball)
    }

    #[test]
    fn a_flat_pass_arrives_as_fast_as_asked() {
        let ball =
            Ball { target: Vec2::new(3000.0, 0.0), lift: Lift::Flat, speed: 2500.0, ..Ball::default() };
        let pass = pass_of(ball);
        let Kick::Flat { speed } = pass.kick else { panic!("{pass:?}") };
        let direction = (ball.target - FROM).normalize();
        let kicked = BallState {
            position: FROM.extend(0.0),
            velocity: (direction * speed).extend(0.0),
            ..Default::default()
        };
        let there = ball::predict(&kicked, &BallModel::default(), pass.time);
        assert!(there.position.truncate().distance(ball.target) < 5.0, "{there:?}");
        assert!((there.velocity.length() - 2500.0).abs() < 5.0, "{there:?}");
        assert!(pass.miss < 5.0 && pass.bounce.is_none());
        // One that only just gets there takes longer.
        let slow = pass_of(Ball { speed: 0.0, ..ball });
        assert!(slow.time > pass.time * 1.5 && slow.miss < 5.0, "{slow:?}");
    }

    #[test]
    fn a_chip_flies_its_share_of_the_way() {
        let ball = Ball { target: Vec2::new(4000.0, 3000.0), flight: 0.5, ..Ball::default() };
        let pass = pass_of(ball);
        assert_eq!(pass.kick, Kick::Chip { distance: 1500.0 });
        let bounce = pass.bounce.unwrap();
        assert!(bounce.distance(Vec2::new(2500.0, 3000.0)) < 1.0, "{bounce}");
        assert!(pass.miss < 5.0, "{pass:?}");
    }

    #[test]
    fn no_kick_is_faster_than_the_rules_allow() {
        let far = Vec2::new(-6000.0, -4500.0);
        for lift in [Lift::Flat, Lift::Chip] {
            let pass = pass_of(Ball { target: far, lift, speed: 6000.0, flight: 1.0 });
            match pass.kick {
                Kick::Flat { speed } => assert!(speed <= MAX_BALL_SPEED),
                Kick::Chip { distance } => {
                    assert!(distance * GRAVITY <= MAX_BALL_SPEED * MAX_BALL_SPEED * 1.001)
                }
                Kick::None => panic!("{lift:?}"),
            }
        }
        // On the spot, and everything finite.
        for lift in [Lift::Flat, Lift::Chip] {
            let pass = pass_of(Ball { target: FROM, lift, ..Ball::default() });
            assert!(pass.miss.is_finite() && pass.time >= Duration::ZERO, "{pass:?}");
        }
    }
}
