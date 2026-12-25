//! A tick does not touch the heap, and the state is what the recording and hot reload need
//! it to be.

mod common;

use base::msg::BallState;
use base::{Record, TeamColor, Vec2, Vec3};
use common::{START, Scene, Vision, ms};
use testkit::{CountingAlloc, assert_no_alloc};
use vision::State;

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

#[test]
fn a_tick_does_not_allocate() {
    // Everything at once: robots in both views, a pass, a chip over a robot, things that
    // look like balls, a camera that comes and goes.
    let mut scene = Scene::new(11);
    for id in 0..8 {
        let x = -3500.0 + 1000.0 * id as f32;
        scene.add_robot(TeamColor::Yellow, id, Vec2::new(x, -1000.0), Vec2::new(300.0, 200.0));
        scene.add_robot(TeamColor::Blue, id, Vec2::new(x, 1000.0), Vec2::new(-200.0, 100.0));
    }
    scene.false_balls = vec![Vec2::new(1000.0, 2500.0), Vec2::new(-2000.0, -2500.0)];
    scene.cameras[1].silent = Some((START + ms(1500), START + ms(2800)));
    // Two robots that stand still and kick: one along the ground, one a chip.
    let kickers = [Vec2::new(-3000.0, 0.0), Vec2::new(-2000.0, -2500.0)];
    for (id, kicker) in kickers.into_iter().enumerate() {
        scene.add_robot(TeamColor::Yellow, 10 + id, kicker, Vec2::ZERO);
    }
    let at_rest = |kicker: Vec2| BallState {
        position: (kicker + Vec2::new(95.0, 0.0)).extend(0.0),
        ..Default::default()
    };
    let moving = |ball: BallState, velocity| BallState { velocity, ..ball };
    let plan = [
        (ms(0), at_rest(kickers[0])),
        (ms(400), moving(at_rest(kickers[0]), Vec3::new(5000.0, 1500.0, 0.0))),
        (ms(1000), at_rest(kickers[1])),
        (ms(2000), moving(at_rest(kickers[1]), Vec3::new(2000.0, 1500.0, 3500.0))),
    ];

    let mut vision = Vision::new(&scene);
    let mut frames = vec![];
    for (after, ball) in plan {
        while scene.now < START + after {
            frames.push(scene.next_frame());
        }
        scene.set_ball(ball);
    }
    while scene.now < START + ms(3500) {
        frames.push(scene.next_frame());
    }
    let geometry = scene.geometry();

    let (mut highest, mut sliding) = (0.0f32, 0);
    assert_no_alloc(|| {
        for (index, frame) in frames.iter().enumerate() {
            vision.see(frame);
            if let Some(ball) = &vision.world.ball {
                highest = highest.max(ball.position.z);
                sliding += u32::from(ball.velocity.truncate().distance(ball.spin * 21.0) > 500.0);
            }
            // The geometry comes every few seconds, between the frames.
            if index % 200 == 0 {
                vision.tick(&vision::Input { geometry: Some(&geometry), detection: None });
            }
        }
    });
    // It did see what it was shown, and the kick estimators have run: only they know of a
    // ball in the air or of one that slides.
    assert!(highest > 300.0, "{highest}");
    assert!(sliding > 20, "{sliding}");
    assert_eq!(vision.world.team(TeamColor::Yellow).len(), 10);
    assert!(vision.world.ball.is_some());
}

#[test]
fn the_state_is_a_record_of_a_size_that_can_be_copied_around() {
    assert_eq!(State::SIZE, State::DESC.size);
    assert!(size_of::<State>() < 256 * 1024, "{}", size_of::<State>());
    // The empty state has no camera, and so no time of its own.
    let state = State::default();
    let mut bytes = vec![0; State::SIZE];
    state.write(&mut bytes);
    assert_eq!(State::read(&bytes), Some(state));
}
