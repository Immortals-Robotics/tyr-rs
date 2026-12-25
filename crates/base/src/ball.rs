//! Where the ball will be: the trajectory model that vision fits kicks with and soccer plans
//! interceptions with.
//!
//! On the ground the ball first slides. Friction pulls it at a fixed deceleration against its
//! slip (the velocity of its lowest point) and turns it at the same time, `1 / inertia_factor`
//! times as fast, until the slip is gone. From then on it rolls and slows down much less. The
//! slip keeps its direction, so a slide is a parabola, and a straight line when the spin is
//! along the velocity. Backspin is real: enough of it brings the ball back.
//!
//! In the air the ball flies without drag and keeps its spin. A bounce keeps a fixed fraction
//! of the horizontal and of the vertical speed and leaves the ball rolling, as in the
//! fixed-loss chip model of the league's vision. A chip that has not bounced yet is one
//! without spin, which is how [`BallState`] carries the difference between the first bounce
//! and the later ones. A hop below `min_hop_height` does not happen: the ball stays on the
//! ground.
//!
//! Predicting in two steps therefore gives the same state as predicting in one.
//!
//! The first bounce gives a ball without spin all the spin of rolling, whatever that costs. With
//! `chip_damping_xy_first_hop² * (1 + inertia_factor)` above 1 (a damping above 0.816 at an
//! inertia of 0.5) the ball gains horizontal energy there. That is a limit of the league's
//! model, not of a real ball.

use glam::{DVec2, Vec2};

use crate::msg::{BallModel, BallState};
use crate::time::Duration;

/// mm/s².
pub const GRAVITY: f32 = 9810.0;

const G: f64 = GRAVITY as f64;

/// Where the hops end if the damping never brings them below `min_hop_height`. With the
/// default model a ball kicked straight up at 10 m/s makes 5.
const MAX_HOPS: usize = 64;

/// The next time a flying ball meets the ground.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Touchdown {
    pub position: Vec2,
    pub after: Duration,
}

/// Where the ball is `after` some time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PathPoint {
    pub position: Vec2,
    pub after: Duration,
}

/// Whether the parameters describe a ball. The other functions here neither panic nor hang
/// without it, but what they return is only right with it.
pub fn usable(model: &BallModel) -> bool {
    let positive = |x: f32| x > 0.0 && x.is_finite();
    let fraction = |x: f32| (0.0..=1.0).contains(&x);
    positive(model.radius)
        && positive(model.slide_deceleration)
        && positive(model.roll_deceleration)
        // No round body has more than a hoop, 1.
        && model.inertia_factor > 0.0
        && model.inertia_factor <= 1.0
        && fraction(model.chip_damping_xy_first_hop)
        && fraction(model.chip_damping_xy_other_hops)
        && fraction(model.chip_damping_z)
        && model.min_hop_height >= 0.0
        && model.min_hop_height.is_finite()
}

/// Whether the ball is in a hop, or about to start one, that `predict` lets it fly. This is
/// the only test for "chipped" the stack uses: a height or an upward speed alone does not
/// make a hop. True exactly when [`next_touchdown`] has one.
pub fn is_flying(ball: &BallState, model: &BallModel) -> bool {
    Motion::new(ball, &Surface::new(model)).is_flying(model)
}

/// The state of the ball after `dt`. A `dt` that is zero or negative returns the ball as it is.
pub fn predict(ball: &BallState, model: &BallModel, dt: Duration) -> BallState {
    if dt <= Duration::ZERO {
        return *ball;
    }
    let surface = Surface::new(model);
    let mut motion = Motion::new(ball, &surface);
    let mut t = dt.as_secs_f64();
    for _ in 0..MAX_HOPS {
        if !motion.is_flying(model) {
            break;
        }
        let flight = motion.flight_time();
        if t < flight {
            let height = motion.height + (motion.climb - 0.5 * G * t) * t;
            return BallState {
                position: (motion.position + motion.velocity * t).as_vec2().extend(height.max(0.0) as f32),
                velocity: motion.velocity.as_vec2().extend((motion.climb - G * t) as f32),
                spin: surface.spin(motion.roll),
                last_seen: ball.last_seen,
            };
        }
        motion.bounce(flight, model);
        t -= flight;
    }
    let (position, velocity, roll) = Ground::new(&motion, &surface).at(t);
    BallState {
        position: position.as_vec2().extend(0.0),
        velocity: velocity.as_vec2().extend(0.0),
        spin: surface.spin(roll),
        last_seen: ball.last_seen,
    }
}

/// Where the ball comes to rest if nothing touches it.
pub fn rest_position(ball: &BallState, model: &BallModel) -> Vec2 {
    predict(ball, model, Duration::MAX).position.truncate()
}

/// `None` when the ball is on the ground, or barely leaves it.
pub fn next_touchdown(ball: &BallState, model: &BallModel) -> Option<Touchdown> {
    let motion = Motion::new(ball, &Surface::new(model));
    if !motion.is_flying(model) {
        return None;
    }
    let flight = motion.flight_time();
    Some(Touchdown {
        position: (motion.position + motion.velocity * flight).as_vec2(),
        after: duration(flight)?,
    })
}

/// The point closest to `point` on the path the ball takes from now until it stops, and when
/// the ball is there. Leaves out everything before the last touchdown of a hop that goes above
/// `max_height`: what remains is the part of the path where a robot can meet the ball.
///
/// The ball need not come near `point`, so check the distance before using the time as an
/// arrival time. A ball that comes back under backspin can pass the same point twice. The
/// first time counts.
pub fn closest_point_on_path(ball: &BallState, model: &BallModel, point: Vec2, max_height: f32) -> PathPoint {
    /// A slide can be curved, and is searched along this many chords. The point found is on
    /// the path. With the default model and 5000 mm/s of sideways spin it is at most 2 mm
    /// further from `point` than the closest one is; the worst found over random models and
    /// spins is 7 mm.
    const SLIDE_CHORDS: i32 = 8;

    let surface = Surface::new(model);
    let mut motion = Motion::new(ball, &surface);
    let mut walk = Walk { target: point.as_dvec2(), elapsed: 0.0, position: motion.position, after: 0.0 };
    for _ in 0..MAX_HOPS {
        if !motion.is_flying(model) {
            break;
        }
        let flight = motion.flight_time();
        let too_high = motion.peak() > f64::from(max_height);
        walk.leg(motion.position, motion.velocity, DVec2::ZERO, flight);
        motion.bounce(flight, model);
        if too_high {
            (walk.position, walk.after) = (motion.position, walk.elapsed);
        }
    }
    let ground = Ground::new(&motion, &surface);
    if ground.slide_time > 0.0 {
        let step = ground.slide_time / f64::from(SLIDE_CHORDS);
        for i in 0..SLIDE_CHORDS {
            let (position, velocity, _) = ground.at(step * f64::from(i));
            walk.leg(position, velocity, ground.slide_acceleration, step);
        }
    }
    let speed = ground.roll_velocity.length();
    if speed > 0.0 {
        let deceleration = ground.roll_velocity * (ground.roll_deceleration / speed);
        // Without rolling friction the ball never stops.
        let time = (speed / ground.roll_deceleration).min(Duration::MAX.as_secs_f64());
        walk.leg(ground.roll_start, ground.roll_velocity, -deceleration, time);
    }
    PathPoint { position: walk.position.as_vec2(), after: Duration::from_secs_f64(walk.after) }
}

/// The search of [`closest_point_on_path`]: the closest point to `target` so far.
struct Walk {
    target: DVec2,
    /// Duration of the legs so far.
    elapsed: f64,
    position: DVec2,
    after: f64,
}

impl Walk {
    /// Goes on for `duration` from `start`, with a constant acceleration.
    fn leg(&mut self, start: DVec2, velocity: DVec2, acceleration: DVec2, duration: f64) {
        let at = |t: f64| start + (velocity + acceleration * (0.5 * t)) * t;
        // Where the target projects onto the chord, and when the ball gets that far along it.
        // Everything here is scaled by the length of the chord.
        let chord = at(duration) - start;
        let along = (self.target - start).dot(chord).min(chord.length_squared());
        let t = if along > 0.0 {
            let speed = velocity.dot(chord);
            let root = (speed * speed + 2.0 * acceleration.dot(chord) * along).max(0.0).sqrt();
            (2.0 * along / (speed + root)).min(duration)
        } else {
            0.0
        };
        let position = at(t);
        // Rounding must not prefer the second pass of a ball that comes back.
        const CLOSER: f64 = 1e-3;
        if position.distance(self.target) + CLOSER < self.position.distance(self.target) {
            (self.position, self.after) = (position, self.elapsed + t);
        }
        self.elapsed += duration;
    }
}

/// The parameters of motion on the ground, made safe to divide by.
struct Surface {
    radius: f64,
    slide: f64,
    roll: f64,
    inertia: f64,
}

impl Surface {
    /// Without friction to slide against, the ball rolls from the start. `max` turns NaN to 0.
    fn new(model: &BallModel) -> Self {
        let slides = model.slide_deceleration > 0.0;
        Self {
            radius: f64::from(model.radius),
            slide: if slides { f64::from(model.slide_deceleration) } else { 1.0 },
            roll: f64::from(model.roll_deceleration.max(0.0)),
            inertia: if slides { f64::from(model.inertia_factor.max(0.0)) } else { 0.0 },
        }
    }

    fn spin(&self, roll: DVec2) -> Vec2 {
        if self.radius > 0.0 { (roll / self.radius).as_vec2() } else { Vec2::ZERO }
    }
}

/// A [`BallState`] in `f64`, split into the horizontal and the vertical.
struct Motion {
    position: DVec2,
    velocity: DVec2,
    /// The spin as a speed: what `velocity` would be if the ball rolled.
    roll: DVec2,
    height: f64,
    /// Upward speed.
    climb: f64,
}

impl Motion {
    fn new(ball: &BallState, surface: &Surface) -> Self {
        Self {
            position: ball.position.truncate().as_dvec2(),
            velocity: ball.velocity.truncate().as_dvec2(),
            roll: ball.spin.as_dvec2() * surface.radius,
            height: f64::from(ball.position.z.max(0.0)),
            climb: f64::from(ball.velocity.z),
        }
    }

    /// How high the ball gets before it lands.
    fn peak(&self) -> f64 {
        let climb = self.climb.max(0.0);
        self.height + climb * climb / (2.0 * G)
    }

    /// Whether the hop this ball is in, seen from the ground up, is high enough to be one.
    fn is_flying(&self, model: &BallModel) -> bool {
        let hop_height = self.height + self.climb * self.climb / (2.0 * G);
        let min = f64::from(model.min_hop_height.max(0.0));
        // Once in the air, rounding must not end a hop that was just high enough to start.
        hop_height > if self.height > 0.0 { 0.999 * min } else { min }
    }

    /// Time until the ball touches the ground.
    fn flight_time(&self) -> f64 {
        (self.climb + (self.climb * self.climb + 2.0 * G * self.height).sqrt()) / G
    }

    /// Moves the ball to the start of the next hop, `flight` being its [`flight_time`](Self::flight_time).
    fn bounce(&mut self, flight: f64, model: &BallModel) {
        let keep = if self.roll == DVec2::ZERO {
            model.chip_damping_xy_first_hop
        } else {
            model.chip_damping_xy_other_hops
        };
        self.position += self.velocity * flight;
        self.velocity *= f64::from(keep);
        self.roll = self.velocity;
        self.climb = (G * flight - self.climb) * f64::from(model.chip_damping_z);
        self.height = 0.0;
    }
}

/// The two phases of a ball on the ground: it slides, and from `slide_time` on it rolls.
struct Ground {
    position: DVec2,
    velocity: DVec2,
    roll: DVec2,
    inertia: f64,
    slide_acceleration: DVec2,
    slide_time: f64,
    roll_start: DVec2,
    roll_velocity: DVec2,
    roll_deceleration: f64,
}

impl Ground {
    fn new(motion: &Motion, surface: &Surface) -> Self {
        let &Motion { position, velocity, roll, .. } = motion;
        let slip = velocity - roll;
        let slip_speed = slip.length();
        // Friction takes `slide` off the velocity and adds `slide / inertia` to the roll.
        let slide_time = slip_speed * surface.inertia / ((1.0 + surface.inertia) * surface.slide);
        let slide_acceleration =
            if slip_speed > 0.0 { slip * (-surface.slide / slip_speed) } else { DVec2::ZERO };
        Self {
            position,
            velocity,
            roll,
            inertia: surface.inertia,
            slide_acceleration,
            slide_time,
            roll_start: position + (velocity + slide_acceleration * (0.5 * slide_time)) * slide_time,
            roll_velocity: velocity + slide_acceleration * slide_time,
            roll_deceleration: surface.roll,
        }
    }

    /// Position, velocity and roll after `t` seconds.
    fn at(&self, t: f64) -> (DVec2, DVec2, DVec2) {
        if t < self.slide_time {
            return (
                self.position + (self.velocity + self.slide_acceleration * (0.5 * t)) * t,
                self.velocity + self.slide_acceleration * t,
                self.roll - self.slide_acceleration * (t / self.inertia),
            );
        }
        let t = t - self.slide_time;
        let speed = self.roll_velocity.length();
        let lost = self.roll_deceleration * t;
        if speed <= lost {
            // `lost` is positive if `speed` is, so the deceleration is too.
            let time = if speed > 0.0 { 0.5 * speed / self.roll_deceleration } else { 0.0 };
            return (self.roll_start + self.roll_velocity * time, DVec2::ZERO, DVec2::ZERO);
        }
        let left = if speed > 0.0 { 1.0 - lost / speed } else { 0.0 };
        let velocity = self.roll_velocity * left;
        (self.roll_start + (self.roll_velocity + velocity) * (0.5 * t), velocity, velocity)
    }
}

/// `None` for NaN and for times that no [`Duration`] can hold.
fn duration(seconds: f64) -> Option<Duration> {
    (seconds.abs() < 1e9).then(|| Duration::from_secs_f64(seconds))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rng::Rng;
    use crate::time::Timestamp;
    use glam::Vec3;
    use testkit::{assert_close, for_seeds};

    fn secs(s: f64) -> Duration {
        Duration::from_secs_f64(s)
    }

    fn kicked(x: f32, y: f32, z: f32) -> BallState {
        BallState { velocity: Vec3::new(x, y, z), ..Default::default() }
    }

    fn rolling(velocity: Vec2, model: &BallModel) -> BallState {
        BallState { velocity: velocity.extend(0.0), spin: velocity / model.radius, ..Default::default() }
    }

    fn random_model(rng: &mut Rng) -> BallModel {
        BallModel {
            radius: rng.range(20.0, 23.0),
            slide_deceleration: rng.range(2000.0, 5000.0),
            roll_deceleration: rng.range(150.0, 500.0),
            inertia_factor: rng.range(0.38, 0.7),
            chip_damping_xy_first_hop: rng.range(0.6, 0.9),
            chip_damping_xy_other_hops: rng.range(0.7, 0.95),
            chip_damping_z: rng.range(0.3, 0.7),
            min_hop_height: rng.range(5.0, 20.0),
        }
    }

    /// Flat or flying, with no spin, with rolling spin or with any spin, sideways included.
    fn random_ball(rng: &mut Rng, model: &BallModel) -> BallState {
        let velocity = rng.in_circle(Vec2::ZERO, 7000.0);
        let spin = match rng.below(3) {
            0 => Vec2::ZERO,
            1 => velocity / model.radius,
            _ => rng.in_circle(Vec2::ZERO, 5000.0) / model.radius,
        };
        let (height, climb) = match rng.below(4) {
            0 | 1 => (0.0, 0.0),
            2 => (0.0, rng.range(0.0, 5000.0)),
            _ => (rng.range(20.0, 1500.0), rng.range(-4000.0, 4000.0)),
        };
        BallState {
            position: rng.in_circle(Vec2::ZERO, 6000.0).extend(height),
            velocity: velocity.extend(climb),
            spin,
            last_seen: Timestamp::from_nanos(5),
        }
    }

    #[track_caller]
    fn assert_same(a: &BallState, b: &BallState, model: &BallModel, mm: f32, mm_per_s: f32) {
        assert!(a.position.distance(b.position) <= mm, "{a:?}\n{b:?}\n{model:?}");
        assert!(a.velocity.distance(b.velocity) <= mm_per_s, "{a:?}\n{b:?}\n{model:?}");
        assert!(a.spin.distance(b.spin) * model.radius <= mm_per_s, "{a:?}\n{b:?}\n{model:?}");
    }

    /// The same physics, stepped. Only the friction force, gravity and the bounce rule are
    /// taken as given; when the ball starts to roll and where it stops come out.
    fn integrate(ball: &BallState, model: &BallModel, time: f64) -> BallState {
        const DT: f64 = 2e-5;
        let radius = f64::from(model.radius);
        let (slide, roll) = (f64::from(model.slide_deceleration), f64::from(model.roll_deceleration));
        // Per unit of m r².
        let inertia = f64::from(model.inertia_factor);
        let mut p = ball.position.as_dvec3();
        let mut v = ball.velocity.as_dvec3();
        let mut w = ball.spin.as_dvec2();
        let mut bounced = ball.spin != Vec2::ZERO;
        let min_climb = (2.0 * G * f64::from(model.min_hop_height)).sqrt();
        let mut flying = p.z > 0.0 || v.z > min_climb;
        if !flying {
            v.z = 0.0;
        }
        for _ in 0..(time / DT).round() as i64 {
            if flying {
                p += v * DT;
                p.z -= 0.5 * G * DT * DT;
                v.z -= G * DT;
                if p.z < 0.0 {
                    // Back to the moment of contact, bounce, and spend the rest of the step.
                    let late = p.z / v.z;
                    p -= v * late;
                    v.z = -(v.z + G * late) * f64::from(model.chip_damping_z);
                    let keep = if bounced {
                        model.chip_damping_xy_other_hops
                    } else {
                        model.chip_damping_xy_first_hop
                    };
                    v.x *= f64::from(keep);
                    v.y *= f64::from(keep);
                    w = v.truncate() / radius;
                    bounced = true;
                    flying = v.z > min_climb;
                    if !flying {
                        v.z = 0.0;
                    }
                    p += v * late;
                    p.z = p.z.max(0.0);
                    v.z -= if flying { G * late } else { 0.0 };
                }
                continue;
            }
            let mut flat = v.truncate();
            let before = flat;
            let slip = flat - w * radius;
            if slip.length() > slide * (1.0 + 1.0 / inertia) * DT {
                let force = -slip.normalize() * slide;
                flat += force * DT;
                w -= force * (DT / (inertia * radius));
            } else {
                // The friction that is left makes the ball roll exactly.
                flat -= slip * (inertia / (1.0 + inertia));
                flat = flat.normalize_or_zero() * (flat.length() - roll * DT).max(0.0);
                w = flat / radius;
            }
            p += ((before + flat) * (0.5 * DT)).extend(0.0);
            v = flat.extend(0.0);
        }
        BallState {
            position: p.as_vec3(),
            velocity: v.as_vec3(),
            spin: w.as_vec2(),
            last_seen: ball.last_seen,
        }
    }

    #[test]
    fn straight_kick_by_hand() {
        // Slides at 3000 until 6000 / 1.5 = 4000 mm/s, which takes 2/3 s and 3333 mm, then
        // rolls for 4000 / 260 s and 4000² / 520 mm.
        let (model, ball) = (BallModel::default(), kicked(6000.0, 0.0, 0.0));
        let half = predict(&ball, &model, secs(1.0 / 3.0));
        assert_close!(half.position.x, 1833.333, 1e-2);
        assert_close!(half.velocity.x, 5000.0, 1e-2);
        assert_close!(half.spin.x * model.radius, 2000.0, 1e-2);
        let switch = predict(&ball, &model, secs(2.0 / 3.0));
        assert_close!(switch.position.x, 3333.333, 1e-2);
        assert_close!(switch.velocity.x, 4000.0, 1e-2);
        assert_close!(switch.spin.x * model.radius, 4000.0, 1e-2);
        let later = predict(&ball, &model, secs(2.0 / 3.0 + 1.0));
        assert_close!(later.position.x, 3333.333 + 3870.0, 1e-2);
        assert_close!(later.velocity.x, 3740.0, 1e-2);
        assert_close!(rest_position(&ball, &model).x, 3333.333 + 30769.23, 1e-1);
    }

    #[test]
    fn chip_by_hand() {
        // 3270 mm/s up flies for 2/3 s, then for 0.47 of that.
        let (model, ball) = (BallModel::default(), kicked(3000.0, 0.0, 3270.0));
        let top = predict(&ball, &model, secs(1.0 / 3.0));
        assert_close!(top.position.x, 1000.0, 1e-2);
        assert_close!(top.position.z, 545.0, 1e-2);
        assert_close!(top.velocity.z, 0.0, 1e-2);
        assert_eq!(top.spin, Vec2::ZERO);
        let touchdown = next_touchdown(&ball, &model).unwrap();
        assert_close!(touchdown.position.x, 2000.0, 1e-2);
        assert_close!(touchdown.after.as_secs_f64(), 2.0 / 3.0, 1e-6);
        assert_eq!(next_touchdown(&top, &model).unwrap().position, touchdown.position);
        let second = predict(&ball, &model, secs(2.0 / 3.0 + 0.1));
        assert_close!(second.position.x, 2240.0, 1e-2);
        assert_close!(second.velocity.x, 2400.0, 1e-2);
        assert_close!(second.velocity.z, 3270.0 * 0.47 - 981.0, 1e-2);
        assert_close!(second.spin.x * model.radius, 2400.0, 1e-2);
        // The second bounce keeps 0.85.
        let third = predict(&ball, &model, secs(2.0 / 3.0 * 1.47 + 0.01));
        assert_close!(third.velocity.x, 2040.0, 1e-2);
    }

    #[test]
    fn agrees_with_stepping_the_physics() {
        for_seeds(150, |seed| {
            let mut rng = Rng::new(seed);
            let model = random_model(&mut rng);
            let ball = random_ball(&mut rng, &model);
            let time = f64::from(rng.range(0.01, 4.0));
            let stepped = integrate(&ball, &model, time);
            let closed = predict(&ball, &model, secs((time / 2e-5).round() * 2e-5));
            assert_same(&closed, &stepped, &model, 0.5, 0.5);
        });
    }

    #[test]
    fn two_steps_equal_one() {
        for_seeds(20_000, |seed| {
            let mut rng = Rng::new(seed);
            let model = random_model(&mut rng);
            let ball = random_ball(&mut rng, &model);
            let (a, b) = (secs(rng.range(0.0, 3.0).into()), secs(rng.range(0.0, 3.0).into()));
            let two = predict(&predict(&ball, &model, a), &model, b);
            assert_same(&two, &predict(&ball, &model, a + b), &model, 0.05, 0.02);
        });
    }

    #[test]
    fn many_small_steps_equal_one() {
        for_seeds(200, |seed| {
            let mut rng = Rng::new(seed);
            let model = random_model(&mut rng);
            let ball = random_ball(&mut rng, &model);
            let mut stepped = ball;
            for _ in 0..240 {
                stepped = predict(&stepped, &model, Duration::from_millis(16));
            }
            let once = predict(&ball, &model, Duration::from_millis(16 * 240));
            assert_same(&stepped, &once, &model, 1.0, 0.5);
        });
    }

    #[test]
    fn energy_never_increases_with_the_default_model() {
        // Only the default: a first bounce that keeps more than 0.816 of the speed adds energy,
        // see the module doc.
        for_seeds(2000, |seed| {
            let mut rng = Rng::new(seed);
            let model = BallModel::default();
            let ball = random_ball(&mut rng, &model);
            // Kicks and bounces leave a flying ball without spin or with that of rolling. A
            // bounce gives it the latter, which would add energy to any other spin.
            let slip = ball.velocity.truncate() - ball.spin * model.radius;
            if is_flying(&ball, &model) && ball.spin != Vec2::ZERO && slip.length() > 0.01 {
                return;
            }
            // Per unit of mass, times two.
            let energy = |b: &BallState| {
                b.velocity.length_squared()
                    + model.inertia_factor * (b.spin * model.radius).length_squared()
                    + 2.0 * GRAVITY * b.position.z
            };
            let mut last = energy(&ball);
            for i in 1..200 {
                let now = energy(&predict(&ball, &model, Duration::from_millis(i * 20)));
                assert!(now <= last * 1.00001 + 0.01, "{last} to {now} at step {i}");
                last = now;
            }
        });
    }

    #[test]
    fn stops_and_stays() {
        for_seeds(1000, |seed| {
            let mut rng = Rng::new(seed);
            let model = random_model(&mut rng);
            let ball = random_ball(&mut rng, &model);
            let rest = rest_position(&ball, &model);
            for time in [secs(100.0), secs(1e6), Duration::MAX] {
                let state = predict(&ball, &model, time);
                // Exactly zero: TyrSharp leaves a rounding error, which has a direction.
                assert_eq!((state.velocity, state.spin), (Vec3::ZERO, Vec2::ZERO));
                assert_eq!(state.position, rest.extend(0.0));
                assert_eq!(predict(&state, &model, secs(1.0)), state);
            }
        });
    }

    #[test]
    fn a_kick_never_moves_backwards() {
        let (model, ball) = (BallModel::default(), kicked(500.0, 0.0, 0.0));
        let mut last = ball;
        for i in 1..3000 {
            let state = predict(&ball, &model, Duration::from_millis(i));
            assert!(state.position.x >= last.position.x && state.velocity.x <= last.velocity.x);
            assert!(state.velocity.x >= 0.0);
            last = state;
        }
    }

    #[test]
    fn backspin_brings_the_ball_back() {
        let model = BallModel::default();
        let ball = BallState { spin: Vec2::new(-4000.0, 0.0) / model.radius, ..kicked(1000.0, 0.0, 0.0) };
        // The slip of 5000 is gone after 5/9 s: 1000 - 3000 * 5/9 = -667.
        let after = predict(&ball, &model, secs(5.0 / 9.0));
        assert_close!(after.velocity.x, -666.667, 1e-2);
        assert_close!(after.spin.x * model.radius, -666.667, 1e-2);

        // Out to 1000² / 6000 mm and back, past where it started.
        let closest = |x: f32| closest_point_on_path(&ball, &model, Vec2::new(x, 50.0), 0.0);
        let behind = closest(-100.0);
        assert_close!(behind.position.x, -100.0, 1e-3);
        assert_close!(predict(&ball, &model, behind.after).position.x, -100.0, 1e-3);
        // Passed twice: 1000 t - 1500 t² = 100 at 0.1225 s and again at 0.5442 s.
        let ahead = closest(100.0);
        assert_close!(ahead.position.x, 100.0, 1e-3);
        assert_close!(ahead.after.as_secs_f64(), 0.12251, 1e-4);
        assert_close!(closest(300.0).position.x, 166.667, 0.5);
        // The first pass counts, whatever the rounding.
        for_seeds(1000, |seed| {
            let mut rng = Rng::new(seed);
            let (forward, start) =
                (rng.in_circle(Vec2::ZERO, 1.0).normalize(), rng.in_circle(Vec2::ZERO, 5000.0));
            let ball = BallState {
                position: start.extend(0.0),
                velocity: (forward * 1000.0).extend(0.0),
                spin: forward * -4000.0 / model.radius,
                ..Default::default()
            };
            let point = start + forward * rng.range(1.0, 160.0);
            assert!(closest_point_on_path(&ball, &model, point, 0.0).after < secs(1.0 / 3.0), "{point}");
        });
    }

    #[test]
    fn a_ball_with_the_slightest_slip_still_stops() {
        // TyrSharp divides by a zero acceleration for a slip between 0.01 and 0.03 mm/s.
        let model = BallModel::default();
        let mut ball = rolling(Vec2::new(1000.0, 0.0), &model);
        ball.velocity.y = 0.02;
        let after = predict(&ball, &model, secs(1.0));
        assert_close!(after.velocity.x, 740.0, 0.1);
        assert_eq!(predict(&ball, &model, secs(10.0)).velocity, Vec3::ZERO);
    }

    #[test]
    fn a_kick_that_barely_lifts_the_ball_slides() {
        // TyrSharp lets it roll at once, twice as far.
        let model = BallModel::default();
        let flat = kicked(6000.0, 0.0, 0.0);
        let lifted = kicked(6000.0, 0.0, 400.0);
        assert_eq!(predict(&lifted, &model, secs(0.5)), predict(&flat, &model, secs(0.5)));
        assert_eq!(rest_position(&lifted, &model), rest_position(&flat, &model));
        assert_eq!(next_touchdown(&lifted, &model), None);
        assert_eq!(next_touchdown(&flat, &model), None);
        assert!(next_touchdown(&kicked(6000.0, 0.0, 450.0), &model).is_some());
    }

    #[test]
    fn a_ball_just_above_the_ground_does_not_jump() {
        // TyrSharp takes it 80 mm back to where such a hop would have started, and gives it
        // 40 ms of rolling at once.
        let model = BallModel::default();
        let mut ball = rolling(Vec2::new(2000.0, 0.0), &model);
        ball.position.z = 8.0;
        let after = predict(&ball, &model, Duration::from_nanos(1));
        assert_close!(after.velocity.x, 2000.0, 1e-3);
        assert_close!(after.position.x, 0.0, 1e-3);
        assert_eq!(after.position.z, 0.0);
    }

    #[test]
    fn a_ball_about_to_bounce_bounces() {
        let model = BallModel::default();
        let ball = kicked(1000.0, 0.0, -2000.0);
        assert_eq!(next_touchdown(&ball, &model).unwrap().after, Duration::ZERO);
        let after = predict(&ball, &model, Duration::from_nanos(1));
        assert_close!(after.velocity.x, 800.0, 1e-2);
        assert_close!(after.velocity.z, 940.0, 1e-2);
    }

    #[test]
    fn no_time_changes_nothing() {
        let mut rng = Rng::new(1);
        let model = BallModel::default();
        for _ in 0..100 {
            let ball = random_ball(&mut rng, &model);
            assert_eq!(predict(&ball, &model, Duration::ZERO), ball);
            assert_eq!(predict(&ball, &model, secs(-1.0)), ball);
            assert_eq!(predict(&ball, &model, secs(1.0)).last_seen, ball.last_seen);
        }
        let still = BallState::default();
        assert_eq!(predict(&still, &model, secs(1.0)), still);
        let here = PathPoint { position: Vec2::ZERO, after: Duration::ZERO };
        assert_eq!(closest_point_on_path(&still, &model, Vec2::ONE, 0.0), here);
    }

    #[test]
    fn time_to_a_point_counts_the_deceleration() {
        // At a constant 6 m/s, as TyrSharp assumes for the goalkeeper, 6 m take 1 s.
        let model = BallModel::default();
        let goal = Vec2::new(6000.0, 0.0);
        let there = closest_point_on_path(&kicked(6000.0, 0.0, 0.0), &model, goal, 0.0);
        assert_close!(there.position.x, 6000.0, 1e-2);
        // 2/3 s for 3333 mm, then 2667 mm from 4000 mm/s.
        assert_close!(there.after.as_secs_f64(), 0.66667 + 0.68178, 1e-3);
        // A ball that stops on the way: 500 / 1.5 mm/s after 23 mm, then 214 mm.
        let short = closest_point_on_path(&kicked(500.0, 0.0, 0.0), &model, goal, 0.0);
        assert_close!(short.position.x, 236.823, 1e-2);
        assert_close!(short.after.as_secs_f64(), 0.05556 + 1.28205, 1e-3);
    }

    #[test]
    fn closest_point_is_the_nearest_of_the_path() {
        for_seeds(500, |seed| {
            let mut rng = Rng::new(seed);
            let model = random_model(&mut rng);
            let ball = random_ball(&mut rng, &model);
            let point = rng.in_circle(Vec2::ZERO, 8000.0);
            let found = closest_point_on_path(&ball, &model, point, f32::INFINITY);
            let there = predict(&ball, &model, found.after).position.truncate();
            assert!(there.distance(found.position) < 0.01, "{found:?} {there} {ball:?} {model:?}");
            for i in 0..10_000 {
                let sample = predict(&ball, &model, Duration::from_millis(i * 2)).position.truncate();
                let closer = found.position.distance(point) - sample.distance(point);
                assert!(closer < 8.0, "{closer} {sample} {found:?} {ball:?} {model:?}");
            }
        });
    }

    #[test]
    fn closest_point_beside_a_curved_slide() {
        let model = BallModel::default();
        for (speed, side) in [(6000.0, 1500.0), (5000.0, 3000.0), (3000.0, 5000.0), (7000.0, 5000.0)] {
            let ball = BallState { spin: Vec2::new(0.0, side) / model.radius, ..kicked(speed, 0.0, 0.0) };
            let path: Vec<Vec2> = (0..8000)
                .map(|i| predict(&ball, &model, Duration::from_micros(i * 500)).position.truncate())
                .collect();
            for_seeds(1000, |seed| {
                let mut rng = Rng::new(seed);
                let point = path[rng.below(4000) as usize] + rng.in_circle(Vec2::ZERO, 8000.0);
                let nearest = path.iter().map(|p| p.distance(point)).fold(f32::INFINITY, f32::min);
                let found = closest_point_on_path(&ball, &model, point, 0.0).position.distance(point);
                assert!(found - nearest < 2.0, "{found} {nearest} for {point}, {speed} {side}");
            });
        }
    }

    #[test]
    fn closest_point_is_not_under_a_high_ball() {
        // Lands at 2000 mm, hops 120 mm high to 2752 mm, and 27 mm high after that.
        let (model, ball) = (BallModel::default(), kicked(3000.0, 0.0, 3270.0));
        let point = Vec2::new(1000.0, 300.0);
        let closest = |max_height| closest_point_on_path(&ball, &model, point, max_height);
        assert_close!(closest(600.0).position.x, 1000.0, 1e-2);
        assert_close!(closest(600.0).after.as_secs_f64(), 1.0 / 3.0, 1e-5);
        assert_close!(closest(150.0).position.x, 2000.0, 1e-2);
        assert_close!(closest(150.0).after.as_secs_f64(), 2.0 / 3.0, 1e-5);
        assert_close!(closest(100.0).position.x, 2752.0, 1e-1);
        assert!(closest(0.0).position.x > 3000.0);
        // On its way down it can already be met.
        let falling = BallState { position: Vec3::new(0.0, 0.0, 100.0), ..kicked(3000.0, 0.0, -2000.0) };
        assert_eq!(closest_point_on_path(&falling, &model, Vec2::ZERO, 150.0).position, Vec2::ZERO);
    }

    #[test]
    fn rounding_does_not_end_a_hop() {
        for_seeds(2000, |seed| {
            let mut rng = Rng::new(seed);
            let model = random_model(&mut rng);
            // Just high enough to fly.
            let mut climb = (2.0 * GRAVITY * model.min_hop_height).sqrt();
            for _ in 0..rng.below(3) {
                climb = climb.next_up();
            }
            let ball = kicked(3000.0, 0.0, climb);
            let mut stepped = ball;
            for _ in 0..100 {
                stepped = predict(&stepped, &model, Duration::from_millis(1));
            }
            assert_same(&stepped, &predict(&ball, &model, secs(0.1)), &model, 0.05, 0.05);
        });
    }

    #[test]
    fn flying_is_what_predict_says_it_is() {
        let model = BallModel::default();
        // Rises, but not to 10 mm.
        assert!(!is_flying(&kicked(3000.0, 0.0, 300.0), &model));
        assert!(!is_flying(&kicked(3000.0, 0.0, 0.0), &model));
        assert!(is_flying(&kicked(3000.0, 0.0, 450.0), &model));
        assert!(is_flying(&kicked(3000.0, 0.0, -500.0), &model));
        // The top of a hop.
        let top = |z| BallState { position: Vec3::new(0.0, 0.0, z), ..Default::default() };
        assert!(is_flying(&top(80.0), &model));
        assert!(!is_flying(&top(8.0), &model));
        for_seeds(1000, |seed| {
            let mut rng = Rng::new(seed);
            let model = random_model(&mut rng);
            let ball = random_ball(&mut rng, &model);
            assert_eq!(is_flying(&ball, &model), next_touchdown(&ball, &model).is_some(), "{ball:?}");
        });
    }

    #[test]
    fn a_model_that_is_not_a_ball_is_not_usable() {
        let good = BallModel::default();
        assert!(usable(&good));
        for_seeds(100, |seed| assert!(usable(&random_model(&mut Rng::new(seed)))));
        type Field = fn(&mut BallModel) -> &mut f32;
        let fields: [(Field, &[f32]); 8] = [
            (|m| &mut m.radius, &[0.0, -21.0]),
            (|m| &mut m.slide_deceleration, &[0.0, -3000.0]),
            (|m| &mut m.roll_deceleration, &[0.0, -260.0]),
            (|m| &mut m.inertia_factor, &[0.0, -0.5, 1.5]),
            (|m| &mut m.chip_damping_xy_first_hop, &[-0.1, 1.1]),
            (|m| &mut m.chip_damping_xy_other_hops, &[-0.1, 1.1]),
            (|m| &mut m.chip_damping_z, &[-0.1, 1.1]),
            (|m| &mut m.min_hop_height, &[-1.0]),
        ];
        for (i, (field, bad)) in fields.into_iter().enumerate() {
            for &value in bad.iter().chain(&[f32::NAN, f32::INFINITY]) {
                let mut model = good;
                *field(&mut model) = value;
                assert!(!usable(&model), "field {i} at {value}");
            }
        }
    }

    #[test]
    fn bad_numbers_neither_hang_nor_panic() {
        // TyrSharp never returns from `RestTime` when a bounce keeps all of the height.
        let bouncy = BallModel { chip_damping_z: 1.0, ..Default::default() };
        assert!(rest_position(&kicked(1000.0, 0.0, 3000.0), &bouncy).is_finite());

        const BAD: [f32; 7] = [0.0, -1.0, 1.0, 1e30, f32::NAN, f32::INFINITY, f32::NEG_INFINITY];
        for_seeds(20_000, |seed| {
            let mut rng = Rng::new(seed);
            let mut any = |good: f32| if rng.below(3) == 0 { BAD[rng.below(7) as usize] } else { good };
            let model = BallModel {
                radius: any(21.0),
                slide_deceleration: any(3000.0),
                roll_deceleration: any(260.0),
                inertia_factor: any(0.5),
                chip_damping_xy_first_hop: any(0.8),
                chip_damping_xy_other_hops: any(0.85),
                chip_damping_z: any(0.47),
                min_hop_height: any(10.0),
            };
            let ball = BallState {
                position: Vec3::new(any(100.0), any(200.0), any(300.0)),
                velocity: Vec3::new(any(3000.0), any(-1000.0), any(2000.0)),
                spin: Vec2::new(any(10.0), any(0.0)),
                last_seen: Timestamp::ZERO,
            };
            predict(&ball, &model, secs(0.7));
            rest_position(&ball, &model);
            next_touchdown(&ball, &model);
            closest_point_on_path(&ball, &model, Vec2::new(any(1.0), 0.0), any(150.0));
            usable(&model);
            is_flying(&ball, &model);
        });

        // Without friction the ball keeps its speed, and without slide friction it rolls.
        let ice = BallModel { roll_deceleration: 0.0, slide_deceleration: 0.0, ..Default::default() };
        assert_eq!(predict(&kicked(1000.0, 0.0, 0.0), &ice, secs(2.0)).position.x, 2000.0);
        let on_ice = closest_point_on_path(&kicked(1000.0, 0.0, 0.0), &ice, Vec2::new(500.0, 9.0), 0.0);
        assert_eq!(on_ice, PathPoint { position: Vec2::new(500.0, 0.0), after: secs(0.5) });
    }
}
