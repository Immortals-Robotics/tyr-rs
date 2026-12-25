//! Vision over pieces of a real match: RoboCup 2026, division A, RoboCIn against TIGERs
//! Mannheim, from the league's log. What is asserted is what the detections themselves show:
//! how long a chip flew, and where each camera saw it.

mod common;

use base::msg::BallState;
use base::{Duration, Vec2};
use common::clip::Clip;
use vision::Config;

/// What vision made of the ball in a clip.
#[derive(Default)]
struct Seen {
    /// Seconds into the clip, and the ball published then.
    balls: Vec<(f64, BallState)>,
    /// Seconds into the clip, and how far the image of the published ball in the camera of
    /// that frame is from the ball the camera detected, mm.
    image_errors: Vec<(f64, f32)>,
    /// The furthest that the ball was published from where it was going, mm.
    worst_jump: f32,
}

impl Seen {
    fn of(clip: &Clip, cfg: &Config) -> Self {
        let mut seen = Self::default();
        clip.replay(cfg, |world, frame| {
            let time = clip.seconds(world.time);
            let Some(ball) = world.ball else {
                return;
            };
            if let Some((before, last)) =
                seen.balls.last().filter(|(before, _)| time > *before && *before > 0.0)
            {
                let expected = last.position + last.velocity * (time - before) as f32;
                seen.worst_jump = seen.worst_jump.max(expected.truncate().distance(ball.position.truncate()));
            }
            seen.balls.push((time, ball));
            let camera = clip.geometry.cameras.iter().find(|camera| camera.camera == frame.camera);
            if let (Some(detected), Some(camera)) = (frame.balls.first(), camera)
                && world.time - ball.last_seen < Duration::from_millis(50)
            {
                let camera = camera.position;
                let stretch = camera.z / (camera.z - ball.position.z);
                let image: Vec2 =
                    camera.truncate() + (ball.position.truncate() - camera.truncate()) * stretch;
                seen.image_errors.push((time, image.distance(detected.position)));
            }
        });
        seen
    }

    fn between(&self, from: f64, to: f64) -> impl Iterator<Item = &BallState> {
        self.balls.iter().filter(move |(time, _)| (from..to).contains(time)).map(|(_, ball)| ball)
    }

    fn highest(&self, from: f64, to: f64) -> f32 {
        self.between(from, to).map(|ball| ball.position.z).fold(0.0, f32::max)
    }

    fn worst_image_error(&self, from: f64, to: f64) -> f32 {
        let errors = self.image_errors.iter().filter(|(time, _)| (from..to).contains(time));
        errors.map(|(_, error)| *error).fold(0.0, f32::max)
    }

    /// When the ball first came down after `from`.
    fn landing(&self, from: f64) -> Option<f64> {
        let mut flying = self.balls.iter().skip_while(|(time, ball)| *time < from || ball.position.z <= 20.0);
        flying.find(|(_, ball)| ball.position.z <= 20.0).map(|(time, _)| *time)
    }
}

fn seen(text: &str, without_balls_of: Option<u32>) -> Seen {
    let mut clip = Clip::parse(text);
    if let Some(camera) = without_balls_of {
        clip = clip.without_balls_of(camera);
    }
    Seen::of(&clip, &Config::default())
}

/// Gravity, mm/s².
const G: f64 = 9810.0;

/// How high a ball gets that is in the air for `flight` seconds, mm.
fn apex(flight: f64) -> f32 {
    (G * flight * flight / 8.0) as f32
}

/// Yellow 10 chips over 1.9 m in front of one camera. The image of the ball leaves the
/// kicker at 0.345 s and runs straight again from 0.855 s, where it lands. The other camera
/// sees the ball only after that.
///
/// One camera knows the height from a few centimetres of image, and a capture time that is
/// 9 ms late moves the image by 35 mm: with the times as sent the same flight is published
/// up to 967 mm high, and jumps by 541 mm when the chip is first believed.
#[test]
fn a_chip_seen_by_one_camera_has_its_height() {
    const KICKED: f64 = 0.345;
    const LANDED: f64 = 0.855;
    let seen = seen(include_str!("clips/chip937.clip"), None);

    let highest = seen.highest(KICKED, LANDED);
    assert!((highest - apex(LANDED - KICKED)).abs() < 60.0, "{highest} mm, not {}", apex(LANDED - KICKED));
    let landing = seen.landing(KICKED).expect("the ball comes down");
    assert!((landing - LANDED).abs() < 0.03, "landed at {landing}");
    assert!(seen.between(0.5, LANDED - 0.03).all(|ball| ball.position.z > 20.0), "in the air all the way");
    assert!(seen.worst_jump < 200.0, "jumped by {} mm", seen.worst_jump);
    // In flight the ball is published where the camera sees it.
    let off = seen.worst_image_error(0.5, LANDED - 0.03);
    assert!(off < 10.0, "{off} mm from its image");
}

/// Blue 2 chips a pass on at 0.352 s, in sight of both cameras. They see the ball in two
/// places while it is in the air and in one again at 1.13 s. The league's trackers both
/// keep this ball on the ground.
#[test]
fn a_chip_seen_by_two_cameras_is_where_both_see_it() {
    const KICKED: f64 = 0.352;
    const LANDED: f64 = 1.13;
    let text = include_str!("clips/flight95.clip");
    let seen = seen(text, None);
    let tracker = Clip::parse(text).tracker.iter().map(|(_, ball)| ball.z).fold(0.0, f32::max);
    assert!(tracker < 100.0, "the clip is of a flight that the league's tracker missed, {tracker} mm");

    let highest = seen.highest(KICKED, LANDED);
    assert!((highest - apex(LANDED - KICKED)).abs() < 60.0, "{highest} mm, not {}", apex(LANDED - KICKED));
    let landing = seen.landing(KICKED).expect("the ball comes down");
    assert!((landing - LANDED).abs() < 0.03, "landed at {landing}");
    assert!(seen.worst_jump < 200.0, "jumped by {} mm", seen.worst_jump);
    // One ball in the air explains what both cameras see, to within what their calibrations
    // disagree by.
    let off = seen.worst_image_error(0.5, LANDED - 0.03);
    assert!(off < 50.0, "{off} mm from its image");
}

/// The same chip with the ball taken out of one camera's frames: what either camera alone
/// makes of it. The height is a tenth to a fifth short and the ball lands 50 ms early, which
/// is what one camera's calibration is good for; it is the same flight, not a wild one.
#[test]
fn either_camera_alone_sees_the_same_chip() {
    const KICKED: f64 = 0.352;
    const LANDED: f64 = 1.13;
    for camera in [0, 1] {
        let seen = seen(include_str!("clips/flight95.clip"), Some(camera));
        let highest = seen.highest(KICKED, LANDED);
        let real = apex(LANDED - KICKED);
        assert!((real * 0.75..real * 1.1).contains(&highest), "without camera {camera}: {highest} mm");
        let landing = seen.landing(KICKED).expect("the ball comes down");
        assert!((landing - LANDED).abs() < 0.08, "without camera {camera}: landed at {landing}");
        assert!(seen.worst_jump < 300.0, "without camera {camera}: jumped by {} mm", seen.worst_jump);
    }
}
