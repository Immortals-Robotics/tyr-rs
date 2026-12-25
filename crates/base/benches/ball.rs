//! The cost of one ball prediction.

use std::hint::black_box;

use base::ball::{closest_point_on_path, predict, time_to_travel};
use base::msg::{BallModel, BallState};
use base::{Duration, Vec2, Vec3};

fn main() {
    let model = BallModel::default();
    let flat = BallState { velocity: Vec3::new(5000.0, 2000.0, 0.0), ..Default::default() };
    let chip = BallState { velocity: Vec3::new(3000.0, 1000.0, 4000.0), ..Default::default() };
    for (name, ball, ms) in [
        ("predict sliding", flat, 100),
        ("predict rolling", flat, 1500),
        ("predict first hop", chip, 100),
        ("predict after all hops", chip, 3000),
    ] {
        let dt = Duration::from_millis(ms);
        testkit::bench(name, || predict(black_box(&ball), black_box(&model), black_box(dt)));
    }
    testkit::bench("time_to_travel in the slide", || {
        time_to_travel(black_box(&flat), black_box(&model), black_box(2000.0))
    });
    testkit::bench("time_to_travel in the roll", || {
        time_to_travel(black_box(&flat), black_box(&model), black_box(6000.0))
    });
    testkit::bench("closest_point_on_path", || {
        closest_point_on_path(black_box(&flat), black_box(&model), black_box(Vec2::new(2000.0, 0.0)), 120.0)
    });
}
