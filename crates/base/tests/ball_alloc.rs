//! The ball model runs inside module ticks, which may not allocate.

use base::ball::{
    closest_point_on_path, kick_speed_for_arrival_speed, kick_speed_for_arrival_time, next_touchdown,
    predict, rest_position, time_to_travel,
};
use base::msg::{BallModel, BallState};
use base::{Duration, Vec2, Vec3};

#[global_allocator]
static ALLOC: testkit::CountingAlloc = testkit::CountingAlloc;

#[test]
fn nothing_allocates() {
    let model = BallModel::default();
    for climb in [0.0, 4000.0] {
        let ball = BallState { velocity: Vec3::new(5000.0, 2000.0, climb), ..Default::default() };
        testkit::assert_no_alloc(|| {
            std::hint::black_box((
                predict(&ball, &model, Duration::from_millis(700)),
                rest_position(&ball, &model),
                next_touchdown(&ball, &model),
                time_to_travel(&ball, &model, 2000.0),
                closest_point_on_path(&ball, &model, Vec2::ZERO, 120.0),
                kick_speed_for_arrival_speed(&model, 2000.0, 1000.0),
                kick_speed_for_arrival_time(&model, 2000.0, Duration::from_secs(1)),
            ))
        });
    }
}
