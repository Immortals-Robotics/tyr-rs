//! Vision from end to end: packets of a simulated scene in, the published world out.

#![allow(clippy::unwrap_used)]

mod common;

use base::msg::raw::{BallHints, ChipModel, Geometry, StraightModel};
use base::msg::{BallState, WorldFrame};
use base::{Angle, Duration, TeamColor, Timestamp, Vec2, Vec3};
use common::{START, Scene, Vision, ms};
use testkit::{assert_close, for_seeds};
use vision::{Input, RoiCfg};

const YELLOW: TeamColor = TeamColor::Yellow;
const BLUE: TeamColor = TeamColor::Blue;

fn rolling(position: Vec2, velocity: Vec2) -> BallState {
    BallState {
        position: position.extend(0.0),
        velocity: velocity.extend(0.0),
        spin: velocity / 21.0,
        ..Default::default()
    }
}

/// A kicked ball: no spin yet.
fn kicked(position: Vec2, velocity: Vec3) -> BallState {
    BallState { position: position.extend(0.0), velocity, ..Default::default() }
}

#[test]
fn an_empty_field_gives_an_empty_world() {
    let mut scene = Scene::new(0);
    let mut vision = Vision::new(&scene);
    assert_eq!(vision.world.id, 1);
    assert_eq!(vision.world.field, scene.field);
    let mut last = vision.world;
    vision.watch(&mut scene, START + ms(500), |_, world| {
        assert_eq!(world.id, last.id + 1);
        assert!(world.time >= last.time);
        assert_eq!(world.ball, None);
        assert!(world.robots.iter().all(|team| team.is_empty()));
        last = *world;
    });
    // The time is that of the newest image, on our clock.
    assert!((scene.now - last.time - ms(5)).abs() < ms(1), "{}", scene.now - last.time);
}

#[test]
fn robots_are_followed_across_the_cameras() {
    for_seeds(5, |seed| {
        let mut scene = Scene::new(seed);
        // One drives from one camera's view into the other's, one turns on the spot in the
        // overlap, one stands in a corner.
        let driver = scene.add_robot(YELLOW, 3, Vec2::new(-2500.0, 800.0), Vec2::new(2000.0, -300.0));
        let turner = scene.add_robot(BLUE, 3, Vec2::new(100.0, -1500.0), Vec2::ZERO);
        scene.steer(turner, Vec2::ZERO, 4.0);
        scene.add_robot(BLUE, 15, Vec2::new(4300.0, 2800.0), Vec2::ZERO);

        let mut vision = Vision::new(&scene);
        let warm = START + ms(300);
        vision.watch(&mut scene, START + ms(2500), |scene, world| {
            if world.time < warm {
                return;
            }
            assert_eq!((world.team(YELLOW).len(), world.team(BLUE).len()), (1, 2));
            for (index, robot) in scene.robots.iter().enumerate() {
                let seen = world.team(robot.team).get(robot.id).unwrap();
                let (position, angle) = scene.robot_at(index, world.time);
                let what = format!("robot {index} at {}", world.time - START);
                assert!(
                    seen.position.distance(position) < 10.0,
                    "{what}: {} mm",
                    seen.position.distance(position)
                );
                assert!(seen.velocity.distance(robot.velocity) < 150.0, "{what}: {}", seen.velocity);
                assert!(seen.angle.distance(angle) < 0.05, "{what}: {} rad", seen.angle.distance(angle));
                assert_close!(seen.angular_velocity, robot.turn_rate, 0.5, "{what}");
                assert!(world.time - seen.last_seen < ms(20), "{what}");
                assert!(seen.quality > 0.2, "{what}");
            }
            let _ = (driver, turner);
        });
        // By now each camera has seen its robots in every one of its last frames.
        assert_eq!(vision.robot(BLUE, 15).unwrap().quality, 1.0);
    });
}

#[test]
fn a_robot_that_leaves_is_dropped() {
    let mut scene = Scene::new(1);
    scene.add_robot(YELLOW, 0, Vec2::new(1000.0, 0.0), Vec2::ZERO);
    scene.add_robot(YELLOW, 1, Vec2::new(-1000.0, 0.0), Vec2::ZERO);
    let mut vision = Vision::new(&scene);
    vision.watch(&mut scene, START + ms(500), |_, _| {});
    assert_eq!(vision.world.team(YELLOW).len(), 2);

    // Taken off the field: nothing in the packets any more.
    let gone = scene.now;
    scene.robots.pop();
    let lifetime = vision.cfg.robot.invisible_lifetime;
    let mut quality = vision.robot(YELLOW, 1).unwrap().quality;
    assert!(quality > 0.4, "{quality}");
    vision.watch(&mut scene, gone + lifetime + ms(100), |scene, world| {
        if let Some(robot) = world.team(YELLOW).get(base::RobotId::from_index(1)) {
            assert!(scene.now - gone < lifetime + ms(50), "kept for {}", scene.now - gone);
            // Meanwhile it says how long it has not been seen, and that less and less of
            // the recent frames show it.
            assert!(robot.last_seen <= gone);
            assert!(robot.quality <= quality, "{} after {quality}", robot.quality);
            quality = robot.quality;
        }
    });
    assert!(quality < 0.05, "{quality}");
    assert_eq!(vision.world.team(YELLOW).len(), 1);
    assert!(vision.robot(YELLOW, 0).is_some());
}

#[test]
fn a_rolling_ball_is_followed_across_the_cameras() {
    for_seeds(5, |seed| {
        let mut scene = Scene::new(seed);
        scene.set_ball(rolling(Vec2::new(-2500.0, 500.0), Vec2::new(2500.0, -400.0)));
        let mut vision = Vision::new(&scene);
        let warm = START + ms(300);
        vision.watch(&mut scene, START + ms(2000), |scene, world| {
            if world.time < warm {
                return;
            }
            let (seen, truth) = (world.ball.unwrap(), scene.ball_at(world.time).unwrap());
            let what = format!("at {}", world.time - START);
            let error = seen.position.distance(truth.position);
            assert!(error < 15.0, "{what}: {error} mm");
            assert!(seen.velocity.distance(truth.velocity) < 250.0, "{what}: {}", seen.velocity);
            assert_eq!(seen.position.z, 0.0);
            assert!(world.time - seen.last_seen < ms(20), "{what}");
        });
    });
}

#[test]
fn things_that_look_like_balls_do_not_take_the_ball() {
    let mut scene = Scene::new(2);
    scene.set_ball(rolling(Vec2::new(-1500.0, 0.0), Vec2::new(1500.0, 0.0)));
    // An orange shoe beside the field, a cable on it, and something right on the ball's path.
    scene.false_balls = vec![Vec2::new(-1000.0, 3200.0), Vec2::new(2000.0, -1000.0), Vec2::new(0.0, 60.0)];
    let mut vision = Vision::new(&scene);
    vision.watch(&mut scene, START + ms(2000), |scene, world| {
        if world.time < START + ms(300) {
            return;
        }
        let (seen, truth) = (world.ball.unwrap(), scene.ball_at(world.time).unwrap());
        let error = seen.position.distance(truth.position);
        assert!(error < 30.0, "at {}: {error} mm", world.time - START);
    });
}

#[test]
fn detections_that_drop_out_change_little() {
    // Real cameras miss things: one frame in ten here, for every robot and ball on its own.
    for_seeds(6, |seed| {
        let mut scene = Scene::new(seed);
        scene.dropout = 0.1;
        scene.add_robot(YELLOW, 1, Vec2::new(-2500.0, -1500.0), Vec2::new(1500.0, 800.0));
        scene.add_robot(BLUE, 2, Vec2::new(1500.0, 1000.0), Vec2::new(-1000.0, -300.0));
        // The ball rolls from one camera to the other, 150 mm past something orange that
        // lies on its way and is seen in every frame the ball is not.
        scene.set_ball(rolling(Vec2::new(-2000.0, 150.0), Vec2::new(1800.0, 0.0)));
        let mut vision = Vision::new(&scene);
        // Once it is known which one the ball is: before that nothing tells them apart.
        vision.watch(&mut scene, START + ms(300), |_, _| {});
        scene.false_balls.push(Vec2::new(-800.0, 0.0));
        scene.false_balls.push(Vec2::new(900.0, 300.0));
        vision.watch(&mut scene, START + ms(2000), |scene, world| {
            let what = format!("seed {seed} at {}", world.time - START);
            let (seen, truth) = (world.ball.unwrap(), scene.ball_at(world.time).unwrap());
            let error = seen.position.distance(truth.position);
            assert!(error < 40.0, "{what}: the ball is {error} mm off, {seen:?}");
            for (index, robot) in scene.robots.iter().enumerate() {
                let seen = world.team(robot.team).get(robot.id).unwrap_or_else(|| panic!("{what}: no robot"));
                let error = seen.position.distance(scene.robot_at(index, world.time).0);
                assert!(error < 25.0, "{what}: robot {index} is {error} mm off");
            }
        });
    });
}

#[test]
fn time_does_not_go_back_when_a_camera_starts_again() {
    use base::msg::raw::{CameraFrame, SourceTime};
    let frame = |camera: u32, number: u32, captured: i64, delay: i64| CameraFrame {
        camera,
        number,
        captured: SourceTime::from_nanos((START + ms(captured)).as_nanos()),
        sent: SourceTime::from_nanos((START + ms(captured)).as_nanos()),
        arrival: START + ms(captured + delay),
        ..Default::default()
    };
    let mut vision = Box::<Vision>::default();
    // The first packet of camera 0 waited 80 ms in the socket while the stack started, so
    // for now its frames are taken to be 80 ms newer than they are.
    vision.see(&frame(0, 500, 0, 80));
    vision.see(&frame(1, 900, 76, 1));
    let before = vision.world.time;
    assert_eq!(before, START + ms(80));
    // The vision software starts again and counts from zero. Its clock is estimated anew,
    // and well this time: the newest frame of any camera is now older than the last world.
    vision.see(&frame(0, 0, 78, 1));
    assert_eq!(vision.world.time, before);
    vision.see(&frame(1, 901, 90, 1));
    assert_eq!(vision.world.time, START + ms(91));
}

#[test]
fn a_lost_ball_stays_where_it_was_seen_last() {
    let mut scene = Scene::new(3);
    scene.set_ball(rolling(Vec2::new(-1500.0, 0.0), Vec2::new(1000.0, 0.0)));
    let mut vision = Vision::new(&scene);
    vision.watch(&mut scene, START + ms(500), |_, _| {});
    let before = vision.world.ball.unwrap();

    // A robot drives over it, say.
    scene.ball = None;
    let lost = scene.now;
    vision.watch(&mut scene, lost + ms(3000), |scene, world| {
        let ball = world.ball.expect("a ball that was seen is never forgotten");
        assert!(ball.last_seen <= lost);
        assert_eq!(ball.position.z, 0.0);
        // The trackers carry it on for a while, at the speed it had; then it stops.
        let carried = (scene.now - lost).min(vision_lifetime()).as_secs_f32();
        assert!(ball.position.distance(before.position) < 100.0 + 1100.0 * carried);
    });
    let ball = vision.world.ball.unwrap();
    assert_eq!((ball.velocity, ball.spin), (Vec3::ZERO, Vec2::ZERO));
    assert!(vision.world.time - ball.last_seen > ms(2900));

    // It is found again wherever it turns up.
    scene.set_ball(rolling(Vec2::new(3000.0, -2000.0), Vec2::ZERO));
    vision.watch(&mut scene, lost + ms(3300), |_, _| {});
    let ball = vision.world.ball.unwrap();
    assert!(ball.position.truncate().distance(Vec2::new(3000.0, -2000.0)) < 10.0, "{ball:?}");
}

#[test]
fn a_ball_that_comes_back_is_not_taken_to_be_at_rest() {
    let mut scene = Scene::new(4);
    scene.set_ball(rolling(Vec2::ZERO, Vec2::ZERO));
    let mut vision = Vision::new(&scene);
    vision.watch(&mut scene, START + ms(500), |_, _| {});
    // Someone picks it up, and long after it is lost rolls it back in close by.
    scene.ball = None;
    vision.watch(&mut scene, START + ms(500) + vision_lifetime() * 2, |_, _| {});
    let lost = vision.world.ball.unwrap();
    assert_eq!(lost.velocity, Vec3::ZERO);
    scene.set_ball(rolling(Vec2::new(50.0, 100.0), Vec2::new(2000.0, 0.0)));
    let back = scene.now;
    // The lost ball is published at rest. That is not something known about the ball: a
    // tracker that started with it would be at a quarter of the speed by now.
    vision.watch(&mut scene, back + ms(100), |_, _| {});
    let seen = vision.world.ball.unwrap();
    assert!(seen.last_seen > back);
    assert!(seen.velocity.x > 1700.0, "{seen:?}");
}

#[test]
fn a_ball_out_of_play_stays_in_sight() {
    let mut scene = Scene::new(7);
    // Out over the goal line, where it lies until it is placed. TyrSharp drops its tracker
    // every second there, and has no ball until the next tracker has grown up.
    scene.set_ball(rolling(Vec2::new(4650.0, 1200.0), Vec2::ZERO));
    let mut vision = Vision::new(&scene);
    vision.watch(&mut scene, START + ms(3500), |_, world| {
        if world.time > START + ms(200) {
            let ball = world.ball.unwrap();
            assert!(world.time - ball.last_seen < ms(20), "at {}", world.time - START);
            assert!(ball.position.truncate().distance(Vec2::new(4650.0, 1200.0)) < 5.0);
        }
    });
}

fn vision_lifetime() -> Duration {
    vision::Config::default().ball.invisible_lifetime
}

/// A robot at the origin with the ball at its kicker, facing along `direction`.
fn kick_scene(seed: u64, direction: Angle) -> Scene {
    let mut scene = Scene::new(seed);
    let kicker = scene.add_robot(YELLOW, 5, Vec2::new(-1500.0, 300.0), Vec2::ZERO);
    scene.robots[kicker].angle = direction;
    scene.set_ball(rolling(Vec2::new(-1500.0, 300.0) + direction.to_vec() * 95.0, Vec2::ZERO));
    scene
}

#[test]
fn a_flat_kick_is_followed_by_the_ball_model() {
    for_seeds(8, |seed| {
        let direction = Angle::from_deg(-170.0 + 45.0 * seed as f32);
        let mut scene = kick_scene(seed, direction);
        let mut vision = Vision::new(&scene);
        vision.watch(&mut scene, START + ms(500), |_, _| {});
        let resting = vision.world.ball.unwrap();
        assert!(resting.velocity.length() < 60.0, "{resting:?}");

        let speed = 5000.0;
        let from = scene.ball_at(scene.now).unwrap().position.truncate();
        scene.set_ball(kicked(from, (direction.to_vec() * speed).extend(0.0)));
        let kick = scene.now;
        vision.watch(&mut scene, kick + ms(450), |scene, world| {
            let (seen, truth) = (world.ball.unwrap(), scene.ball_at(world.time).unwrap());
            let age = world.time - kick;
            let what = format!("seed {seed}, {age} after the kick");
            let error = seen.position.distance(truth.position);
            // The trackers cannot know of the kick before the detector does, and by then the
            // ball is a few frames ahead of them. With the fit they catch up at once.
            assert!(error < 100.0, "{what}: {error} mm");
            if age > ms(150) {
                assert!(error < 15.0, "{what}: {error} mm");
                let off = seen.velocity.distance(truth.velocity);
                assert!(off < 250.0, "{what}: {} against {}", seen.velocity, truth.velocity);
                // Only a fit knows that a kicked ball slides: its surface is slower than it.
                let surface = seen.spin * 21.0;
                assert!(surface.length() < seen.velocity.length() - 300.0, "{what}: spin {surface}");
                assert_eq!(seen.position.z, 0.0, "{what}");
            }
        });
    });
}

#[test]
fn a_chipped_ball_is_followed_through_the_air() {
    for_seeds(6, |seed| {
        let direction = Angle::from_deg(-30.0 + 15.0 * seed as f32);
        let mut scene = kick_scene(seed, direction);
        let mut vision = Vision::new(&scene);
        vision.watch(&mut scene, START + ms(500), |_, _| {});

        let from = scene.ball_at(scene.now).unwrap().position.truncate();
        scene.set_ball(kicked(from, (direction.to_vec() * 3000.0).extend(3500.0)));
        let kick = scene.now;
        let (mut highest, mut flying) = (0.0f32, 0);
        vision.watch(&mut scene, kick + ms(650), |scene, world| {
            let (seen, truth) = (world.ball.unwrap(), scene.ball_at(world.time).unwrap());
            let age = world.time - kick;
            highest = highest.max(seen.position.z);
            if age > ms(350) {
                let what = format!("seed {seed}, {age} after the kick");
                let error = seen.position.distance(truth.position);
                assert!(error < 150.0, "{what}: {error} mm, {seen:?} against {truth:?}");
                assert!(seen.velocity.distance(truth.velocity) < 600.0, "{what}: {seen:?} against {truth:?}");
                flying += 1;
            }
        });
        // The flight tops out at 3.5² / (2 · 9.81) m.
        assert!(flying > 10);
        assert_close!(highest, 624.0, 120.0, "seed {seed}");
    });
}

#[test]
fn a_chip_over_a_defender_is_a_chip() {
    // A free kick over the robot that stands half a metre in front of the ball. Until the
    // chip is told from a flat kick, the ball looks like one that rolls into that robot.
    // TyrSharp ends the kick there, and the ball is on the ground for its whole flight.
    for_seeds(6, |seed| {
        let direction = Angle::from_deg(-30.0 + 15.0 * seed as f32);
        let mut scene = kick_scene(seed, direction);
        let from = scene.ball_at(scene.now).unwrap().position.truncate();
        let gap = 350.0 + 50.0 * seed as f32;
        scene.add_robot(BLUE, 3, from + direction.to_vec() * gap, Vec2::ZERO);
        let mut vision = Vision::new(&scene);
        vision.watch(&mut scene, START + ms(500), |_, _| {});

        scene.set_ball(kicked(from, (direction.to_vec() * 3000.0).extend(3500.0)));
        let kick = scene.now;
        let mut flying = 0;
        vision.watch(&mut scene, kick + ms(650), |scene, world| {
            let (seen, truth) = (world.ball.unwrap(), scene.ball_at(world.time).unwrap());
            let age = world.time - kick;
            if age > ms(400) {
                let what = format!("seed {seed}, {age} after the kick");
                let error = seen.position.distance(truth.position);
                assert!(error < 150.0, "{what}: {error} mm, {seen:?} against {truth:?}");
                flying += 1;
            }
        });
        assert!(flying > 10);
    });
}

#[test]
fn a_ball_kicked_into_a_robot_stays_on_the_ground() {
    // The other side of the test above: the chip estimator lives on after the flat one has
    // seen the ball reach a robot, and must not make a flight of what comes after. Whatever
    // comes off a robot can be fitted as some chip, so this is counted, not ruled out.
    let (mut kicks, mut flights) = (0, 0);
    let mut seed = 0;
    for kicker in [Vec2::new(-1500.0, 300.0), Vec2::new(3500.0, -2500.0), Vec2::new(-4000.0, 2500.0)] {
        for degrees in [-150.0, -60.0, 0.0, 45.0, 120.0] {
            for (gap, speed) in [(350.0, 2000.0), (500.0, 4000.0), (800.0, 6000.0), (1600.0, 3000.0)] {
                // How it comes off the robot: turned by this much, with this share of its speed.
                for (turn, kept) in [(140.0, 0.33), (180.0, 0.5), (60.0, 0.6), (0.0, 0.0)] {
                    seed += 1;
                    let direction = Angle::from_deg(degrees);
                    let from = kicker + direction.to_vec() * 95.0;
                    let defender = from + direction.to_vec() * gap;
                    if !scene_field().contains(defender) {
                        continue;
                    }
                    let mut scene = Scene::new(seed);
                    let robot = scene.add_robot(YELLOW, 5, kicker, Vec2::ZERO);
                    scene.robots[robot].angle = direction;
                    scene.add_robot(BLUE, 3, defender, Vec2::ZERO);
                    scene.set_ball(rolling(from, Vec2::ZERO));
                    let mut vision = Vision::new(&scene);
                    vision.watch(&mut scene, START + ms(500), |_, _| {});

                    scene.set_ball(kicked(from, (direction.to_vec() * speed).extend(0.0)));
                    let kick = scene.now;
                    let mut highest = 0.0f32;
                    let touch = Duration::from_secs_f32((gap - 90.0 - 21.0) / speed);
                    vision.watch(&mut scene, kick + touch, |_, world| {
                        highest = highest.max(world.ball.map_or(0.0, |ball| ball.position.z));
                    });
                    let at = scene.ball_at(scene.now).unwrap().position.truncate();
                    let away = (direction + Angle::from_deg(turn)).to_vec() * speed * kept;
                    scene.set_ball(rolling(at, away));
                    vision.watch(&mut scene, kick + ms(1500), |_, world| {
                        highest = highest.max(world.ball.map_or(0.0, |ball| ball.position.z));
                    });
                    kicks += 1;
                    flights += usize::from(highest > 0.0);
                }
            }
        }
    }
    // Without a bar for the chip fit to clear, one in three of these flies. A few always
    // do: what comes off the robot starts estimators of its own.
    assert!(kicks > 100, "{kicks}");
    assert!(flights * 20 <= kicks, "{flights} of {kicks} kicks into a robot were published as a flight");
}

fn scene_field() -> base::geom::Rect {
    Scene::new(0).field.playing_area(-300.0)
}

#[test]
fn a_ball_lost_in_the_air_is_put_on_the_ground() {
    let mut scene = kick_scene(8, Angle::from_deg(20.0));
    let mut vision = Vision::new(&scene);
    // The trackers give up before the ball would have landed.
    vision.cfg.ball.invisible_lifetime = ms(200);
    vision.watch(&mut scene, START + ms(500), |_, _| {});
    let from = scene.ball_at(scene.now).unwrap().position.truncate();
    scene.set_ball(kicked(from, Vec3::new(2500.0, 900.0, 4000.0)));
    let kick = scene.now;
    vision.watch(&mut scene, kick + ms(350), |_, _| {});
    let flying = vision.world.ball.unwrap();
    assert!(flying.position.z > 500.0, "{flying:?}");

    // It flies out of sight: over the wall, or too high for the cameras. As long as a
    // tracker lives, the fit says where it is.
    scene.ball = None;
    vision.watch(&mut scene, kick + ms(500), |_, _| {});
    let unseen = vision.world.ball.unwrap();
    assert!(unseen.position.z > 500.0 && unseen.last_seen < kick + ms(370), "{unseen:?}");
    // Then it is lost, 150 ms before it would have come down. TyrSharp leaves it hanging in
    // the air where it was, for as long as it stays lost.
    vision.watch(&mut scene, kick + ms(660), |_, _| {});
    let lost = vision.world.ball.unwrap();
    assert_eq!((lost.position.z, lost.velocity, lost.spin), (0.0, Vec3::ZERO, Vec2::ZERO));
    assert!(lost.position.truncate().distance(unseen.position.truncate()) < 400.0);
    assert!(lost.last_seen < kick + ms(370));
    vision.watch(&mut scene, kick + ms(2500), |_, _| {});
    assert_eq!(vision.world.ball, Some(lost));
}

#[test]
fn a_camera_that_falls_silent_is_forgotten_and_the_rest_carries_on() {
    let mut scene = Scene::new(4);
    scene.add_robot(YELLOW, 1, Vec2::new(-3000.0, 0.0), Vec2::new(0.0, 500.0));
    scene.add_robot(YELLOW, 2, Vec2::new(0.0, 0.0), Vec2::new(0.0, 500.0));
    scene.add_robot(YELLOW, 3, Vec2::new(3000.0, 0.0), Vec2::new(0.0, 500.0));
    scene.set_ball(rolling(Vec2::new(2000.0, -1000.0), Vec2::new(0.0, 800.0)));
    let silence = START + ms(1000);
    scene.cameras[0].silent = Some((silence, START + ms(4000)));

    let mut vision = Vision::new(&scene);
    let timeout = vision.cfg.camera_timeout;
    let mut last = Timestamp::ZERO;
    vision.watch(&mut scene, START + ms(3500), |scene, world| {
        // Time goes on with the camera that is left.
        assert!(world.time >= last);
        assert!(scene.now - world.time < ms(30));
        last = world.time;
        if world.time < START + ms(300) {
            return;
        }
        // What the other camera sees is as good as before, the robot in the overlap too.
        for index in [1, 2] {
            let seen = world.team(YELLOW).get(scene.robots[index].id).unwrap();
            let error = seen.position.distance(scene.robot_at(index, world.time).0);
            assert!(error < 10.0, "robot {index} at {}: {error} mm", world.time - START);
        }
        let error = world.ball.unwrap().position.distance(scene.ball_at(world.time).unwrap().position);
        assert!(error < 15.0, "ball at {}: {error} mm", world.time - START);
        // What only the silent camera saw goes with it.
        let alone = world.team(YELLOW).get(scene.robots[0].id);
        if world.time < silence {
            assert!(alone.is_some());
        } else if let Some(robot) = alone {
            assert!(world.time - silence < timeout + ms(50));
            assert!(robot.last_seen < silence);
        }
    });
    assert_eq!(vision.world.team(YELLOW).len(), 2);

    // It comes back.
    vision.watch(&mut scene, START + ms(4500), |_, _| {});
    assert_eq!(vision.world.team(YELLOW).len(), 3);
}

/// Runs a scene with a ball and robots in both views and returns every world published.
fn busy_scene(
    prepare: impl FnOnce(&mut Scene),
    each: impl Fn(&mut Vision, &base::msg::raw::CameraFrame),
) -> Vec<WorldFrame> {
    let mut scene = Scene::new(5);
    scene.add_robot(YELLOW, 1, Vec2::new(-3000.0, 0.0), Vec2::new(900.0, 500.0));
    scene.add_robot(BLUE, 2, Vec2::new(200.0, -2000.0), Vec2::new(-700.0, 1500.0));
    scene.set_ball(rolling(Vec2::new(2000.0, -1000.0), Vec2::new(-3000.0, 800.0)));
    prepare(&mut scene);
    let mut vision = Vision::new(&scene);
    let mut worlds = vec![];
    while scene.now < START + ms(1500) {
        let frame = scene.next_frame();
        each(&mut vision, &frame);
        worlds.push(vision.world);
    }
    worlds
}

fn assert_same_world(a: &WorldFrame, b: &WorldFrame, tolerance: f32) {
    let what = format!("at {}", a.time - START);
    assert!((a.time - b.time).abs() < Duration::from_micros(300), "{what}: {}", a.time - b.time);
    for team in TeamColor::BOTH {
        assert_eq!(a.team(team).mask(), b.team(team).mask(), "{what}");
        for ((_, a), (_, b)) in a.team(team).iter().zip(b.team(team).iter()) {
            assert!(a.position.distance(b.position) <= tolerance, "{what}: {a:?}\n{b:?}");
            assert!(a.velocity.distance(b.velocity) <= 20.0 * tolerance, "{what}: {a:?}\n{b:?}");
        }
    }
    match (a.ball, b.ball) {
        (Some(a), Some(b)) => {
            assert!(a.position.distance(b.position) <= 2.0 * tolerance, "{what}: {a:?}\n{b:?}");
            assert!(a.velocity.distance(b.velocity) <= 40.0 * tolerance, "{what}: {a:?}\n{b:?}");
        }
        (a, b) => assert_eq!(a, b, "{what}"),
    }
}

#[test]
fn the_same_packets_give_the_same_world() {
    let run = || busy_scene(|_| {}, |vision, frame| vision.see(frame));
    assert_eq!(run(), run());
}

#[test]
fn the_clocks_of_the_camera_computers_do_not_matter() {
    let reference = busy_scene(|_| {}, |vision, frame| vision.see(frame));
    // One computer is three seconds ahead, the other five hours behind.
    let skewed = busy_scene(
        |scene| {
            scene.cameras[0].clock = Duration::from_secs(3);
            scene.cameras[1].clock = Duration::from_secs(-5 * 3600);
        },
        |vision, frame| vision.see(frame),
    );
    assert_eq!(reference.len(), skewed.len());
    for (a, b) in reference.iter().zip(&skewed) {
        assert_same_world(a, b, 0.5);
    }
}

/// Like [`busy_scene`], with a pass that a second robot sends back as a chip.
fn kicked_scene(each: impl Fn(&mut Vision, &base::msg::raw::CameraFrame)) -> Vec<WorldFrame> {
    let mut scene = kick_scene(5, Angle::from_deg(10.0));
    let receiver = Vec2::new(500.0, 650.0);
    scene.add_robot(BLUE, 2, receiver, Vec2::ZERO);
    scene.robots[1].angle = Angle::from_deg(-170.0);
    let mut vision = Vision::new(&scene);
    let mut worlds = vec![];
    let mut run = |scene: &mut Scene, until: Timestamp| {
        while scene.now < until {
            let frame = scene.next_frame();
            each(&mut vision, &frame);
            worlds.push(vision.world);
        }
    };
    run(&mut scene, START + ms(300));
    let from = scene.ball_at(scene.now).unwrap().position.truncate();
    scene.set_ball(kicked(from, (Angle::from_deg(10.0).to_vec() * 4000.0).extend(0.0)));
    run(&mut scene, START + ms(700));
    let back = Angle::from_deg(-170.0).to_vec();
    scene.set_ball(kicked(receiver + back * 95.0, (back * 2500.0).extend(3000.0)));
    run(&mut scene, START + ms(1500));
    worlds
}

#[test]
fn repeated_and_late_packets_change_nothing() {
    // Every packet comes twice, and the one before it once more after it.
    let repeat = || {
        let previous = std::cell::Cell::new(None);
        move |vision: &mut Vision, frame: &base::msg::raw::CameraFrame| {
            vision.see(frame);
            vision.see(frame);
            if let Some(late) = previous.replace(Some(*frame)) {
                vision.see(&late);
            }
        }
    };
    let see = |vision: &mut Vision, frame: &base::msg::raw::CameraFrame| vision.see(frame);
    let (reference, repeated) = (busy_scene(|_| {}, see), busy_scene(|_| {}, repeat()));
    for (a, b) in reference.iter().zip(&repeated) {
        assert_eq!((a.time, a.ball, a.robots), (b.time, b.ball, b.robots), "at {}", a.time - START);
    }

    // With kicks too: no detection is counted twice, and no tracker is told twice how the
    // kicked ball moves.
    let (reference, repeated) = (kicked_scene(see), kicked_scene(repeat()));
    let fast = |world: &&WorldFrame| world.ball.is_some_and(|ball| ball.velocity.length() > 2000.0);
    assert!(reference.iter().filter(fast).count() > 50);
    assert!(reference.iter().any(|world| world.ball.is_some_and(|ball| ball.position.z > 200.0)));
    for (a, b) in reference.iter().zip(&repeated) {
        assert_eq!((a.time, a.ball, a.robots), (b.time, b.ball, b.robots), "at {}", a.time - START);
    }
}

#[test]
fn a_shared_field_shows_only_the_half_in_the_region_of_interest() {
    for sign in [1.0, -1.0] {
        let mut scene = Scene::new(6);
        for (id, x) in [-3000.0, -500.0, 500.0, 3000.0].into_iter().enumerate() {
            scene.add_robot(YELLOW, id, Vec2::new(x, 1000.0), Vec2::ZERO);
        }
        // Our half has a ball, and so has theirs. Theirs is the one seen first and better.
        scene.set_ball(rolling(Vec2::new(-2000.0 * sign, 0.0), Vec2::ZERO));
        scene.false_balls.push(Vec2::new(2000.0 * sign, 0.0));
        let mut vision = Vision::new(&scene);
        let area = [Vec2::new(0.0, -5200.0), Vec2::new(6700.0 * sign, 5200.0)];
        vision.cfg.roi = RoiCfg { enabled: true, area };
        vision.watch(&mut scene, START + ms(500), |_, world| {
            assert!(world.team(YELLOW).iter().all(|(_, robot)| robot.position.x * sign > 0.0));
            assert!(world.ball.is_none_or(|ball| ball.position.x * sign > 0.0));
        });
        assert_eq!(vision.world.team(YELLOW).len(), 2);
        assert!(vision.world.ball.is_some());
    }
}

#[test]
fn the_ball_model_comes_from_the_config_or_from_vision() {
    let mut vision = Box::<Vision>::default();
    let hints = BallHints {
        radius: Some(21.5),
        straight: Some(StraightModel {
            slide_deceleration: 3600.0,
            roll_deceleration: 400.0,
            k_switch: 0.65,
        }),
        chip: Some(ChipModel { damping_xy_first_hop: 0.75, damping_xy_other_hops: 0.95, damping_z: 0.5 }),
    };
    let geometry = Geometry { ball: hints, ..Default::default() };
    vision.cfg.ball_model.roll_deceleration = 300.0;
    vision.tick(&Input { geometry: Some(&geometry), detection: None });
    let model = vision.world.ball_model;
    assert_eq!((model.radius, model.slide_deceleration, model.roll_deceleration), (21.0, 3000.0, 300.0));

    // Switched on, it applies from the next tick, without a new geometry packet.
    vision.cfg.ball_model.use_vision = true;
    vision.tick(&Input::default());
    let model = vision.world.ball_model;
    assert_eq!((model.radius, model.slide_deceleration, model.roll_deceleration), (21.5, 3600.0, 400.0));
    assert_close!(model.inertia_factor, 1.0 / 0.65 - 1.0, 1e-6);
    assert_eq!(
        (model.chip_damping_xy_first_hop, model.chip_damping_xy_other_hops, model.chip_damping_z),
        (0.75, 0.95, 0.5)
    );
    // What vision does not say stays as configured.
    let geometry =
        Geometry { ball: BallHints { radius: Some(22.0), ..Default::default() }, ..Default::default() };
    vision.tick(&Input { geometry: Some(&geometry), detection: None });
    let model = vision.world.ball_model;
    assert_eq!((model.radius, model.slide_deceleration, model.roll_deceleration), (22.0, 3000.0, 300.0));
    // Fields that were never set read as zero. A ball that never slows down is no ball, and
    // every prediction made with it would be wrong, so nothing of that packet is taken.
    let unset = BallHints { radius: Some(22.0), straight: Some(StraightModel::default()), chip: None };
    let geometry = Geometry { ball: unset, ..Default::default() };
    vision.tick(&Input { geometry: Some(&geometry), detection: None });
    let model = vision.world.ball_model;
    assert!(base::ball::usable(&model));
    assert_eq!((model.radius, model.slide_deceleration, model.roll_deceleration), (21.0, 3000.0, 300.0));
}

/// The GUI does not link this crate: it finds the region of interest by these names and types,
/// in `tyr_gui::panes::field::roi`.
#[test]
fn the_region_of_interest_is_where_the_gui_looks_for_it() {
    let schema = config::schema::<vision::Config>();
    let kind = |path: &str| schema.iter().find(|entry| entry.path == path).map(|entry| entry.kind.clone());
    assert_eq!(kind("roi.enabled"), Some(config::Kind::Bool));
    let corners = config::Kind::Array { len: 2, item: Box::new(config::Kind::Vec2) };
    assert_eq!(kind("roi.area"), Some(corners));
}
