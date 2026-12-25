//! Turns what the cameras see into the filtered world.
//!
//! Every camera reports the robots and balls of its own part of the field, in its own time
//! and with its own noise. Per [camera] a Kalman filter follows each [robot] and each
//! candidate [ball]. What the cameras track is merged, weighted by how sure each one is,
//! into one set of robots and one ball. Around a [kick] a constant-velocity filter is wrong,
//! so the ball's velocity, spin and height then come from a fit of the ball model to the
//! detections since the kick.
//!
//! [`tick`] runs once per packet from the cameras and publishes the world as of the newest
//! frame of any camera.

#![forbid(unsafe_code)]
#![forbid(clippy::disallowed_macros, clippy::disallowed_methods, clippy::disallowed_types)]

pub mod ball;
pub mod camera;
pub mod clock;
pub mod collision;
pub mod kick;
pub mod robot;

use base::field::FieldGeometry;
use base::geom::Rect;
use base::msg::raw::{BallHints, CameraCalibration, CameraFrame, Geometry, MAX_CAMERAS};
use base::msg::{BallModel, BallState, WorldFrame};
use base::{Duration, FixedVec, RobotId, TeamColor, Timestamp, Vec2, Vec3};
use record::{Color, draw, log, plot};

use camera::{Camera, Scene};
use kick::{KickEvent, KickFit, Kicks, Robots};

#[derive(config::Config, Clone, Copy, Debug, PartialEq)]
pub struct Config {
    /// A camera that has sent nothing for this long is forgotten with all it tracks
    #[config(default = Duration::from_secs(1), range = Duration::from_millis(50)..=Duration::from_secs(60))]
    pub camera_timeout: Duration,
    pub roi: RoiCfg,
    pub clock: clock::ClockCfg,
    pub robot: robot::RobotCfg,
    pub ball: ball::BallCfg,
    pub ball_model: BallModelCfg,
    pub kick: kick::KickCfg,
}

/// The region of interest: the part of the field that is looked at. For when teams share a
/// field, or a camera sees what it should not. The GUI reads these two by name to show and
/// place the region.
#[derive(config::Config, Clone, Copy, Debug, PartialEq)]
pub struct RoiCfg {
    /// Ignore every detection outside the region
    #[config(default = false, user)]
    pub enabled: bool,
    /// Two opposite corners of the region
    #[config(
        default = [Vec2::new(-6700.0, -5200.0), Vec2::new(6700.0, 5200.0)],
        unit = "mm",
        range = -20000.0..=20000.0,
        user
    )]
    pub area: [Vec2; 2],
}

impl RoiCfg {
    /// Whether `position` is looked at, or is no further than `margin` from what is.
    fn contains(&self, position: Vec2, margin: f32) -> bool {
        let [a, b] = self.area;
        !self.enabled || Rect::from_corners(a, b).expanded(margin).contains(position)
    }
}

/// How the ball moves. Published with every frame, for whoever predicts the ball.
#[derive(config::Config, Clone, Copy, Debug, PartialEq)]
pub struct BallModelCfg {
    /// Take from the vision geometry what it says about the ball, in place of the values
    /// below
    #[config(default = false)]
    pub use_vision: bool,
    /// Radius of the ball
    #[config(default = 21.0, unit = "mm", range = 10.0..=50.0)]
    pub radius: f32,
    /// How fast a sliding ball slows down
    #[config(default = 3000.0, unit = "mm/s²", range = 1.0..=20000.0)]
    pub slide_deceleration: f32,
    /// How fast a rolling ball slows down
    #[config(default = 260.0, unit = "mm/s²", range = 1.0..=5000.0)]
    pub roll_deceleration: f32,
    /// Moment of inertia of the ball over mass times radius squared: 0.4 for a solid ball,
    /// 0.67 for a hollow one
    #[config(default = 0.5, range = 0.1..=1.0)]
    pub inertia_factor: f32,
    /// Part of its horizontal speed a chipped ball keeps over its first bounce
    #[config(default = 0.8, range = 0.0..=1.0)]
    pub chip_damping_xy_first_hop: f32,
    /// Part of its horizontal speed a chipped ball keeps over every later bounce
    #[config(default = 0.85, range = 0.0..=1.0)]
    pub chip_damping_xy_other_hops: f32,
    /// Part of its vertical speed a chipped ball keeps over a bounce
    #[config(default = 0.47, range = 0.0..=1.0)]
    pub chip_damping_z: f32,
    /// A bounce that would not reach this height ends the flight
    #[config(default = 10.0, unit = "mm", range = 0.0..=100.0)]
    pub min_hop_height: f32,
}

impl BallModelCfg {
    /// The model in force, given what the vision geometry says about the ball. What vision
    /// says is only taken when it describes a ball: a deceleration of zero, as an unset
    /// field reads, would have every prediction wrong.
    pub fn model(&self, hints: &BallHints) -> BallModel {
        let hinted = self.with_hints(hints);
        if base::ball::usable(&hinted) { hinted } else { self.own() }
    }

    fn own(&self) -> BallModel {
        BallModel {
            radius: self.radius,
            slide_deceleration: self.slide_deceleration,
            roll_deceleration: self.roll_deceleration,
            inertia_factor: self.inertia_factor,
            chip_damping_xy_first_hop: self.chip_damping_xy_first_hop,
            chip_damping_xy_other_hops: self.chip_damping_xy_other_hops,
            chip_damping_z: self.chip_damping_z,
            min_hop_height: self.min_hop_height,
        }
    }

    /// The model with what vision says in it, whether or not that describes a ball.
    fn with_hints(&self, hints: &BallHints) -> BallModel {
        let mut model = self.own();
        if !self.use_vision {
            return model;
        }
        if let Some(radius) = hints.radius {
            model.radius = radius;
        }
        if let Some(straight) = hints.straight {
            model.slide_deceleration = straight.slide_deceleration;
            model.roll_deceleration = straight.roll_deceleration;
            if let Some(inertia_factor) = BallModel::inertia_factor_from_k_switch(straight.k_switch) {
                model.inertia_factor = inertia_factor;
            }
        }
        if let Some(chip) = hints.chip {
            model.chip_damping_xy_first_hop = chip.damping_xy_first_hop;
            model.chip_damping_xy_other_hops = chip.damping_xy_other_hops;
            model.chip_damping_z = chip.damping_z;
        }
        model
    }
}

/// What one tick takes in: at most one packet of each kind.
#[derive(Clone, Copy, Debug, Default)]
pub struct Input<'a> {
    pub detection: Option<&'a CameraFrame>,
    pub geometry: Option<&'a Geometry>,
}

/// Everything vision remembers between ticks.
#[derive(base::Record, Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct State {
    /// The cameras heard from lately, by ascending id.
    cameras: FixedVec<Camera, MAX_CAMERAS>,
    /// Where each camera hangs. Kept when a camera falls silent: it will be in the same place
    /// when it comes back.
    calibrations: FixedVec<CameraCalibration, MAX_CAMERAS>,
    field: FieldGeometry,
    hints: BallHints,
    kicks: Kicks,
    /// When the slow kick detector last found a kick, on any camera.
    slow_kick: Option<Timestamp>,
    frame_id: u64,
    /// The time of the frame last published. It never goes back.
    time: Timestamp,
    ball: Option<BallState>,
    /// Whether a tracker followed the ball in that frame.
    ball_tracked: bool,
    robots: Robots,
}

/// Takes in one packet and writes the world as vision knows it into `out`: its id, time,
/// ball, robots, field and ball model. The referee's part of `out` is left as it is.
pub fn tick(state: &mut State, input: &Input<'_>, cfg: &Config, out: &mut WorldFrame) {
    if let Some(geometry) = input.geometry {
        on_geometry(state, geometry, cfg);
    }
    let model = cfg.ball_model.model(&state.hints);

    let frame_camera = input.detection.and_then(|frame| {
        let scene = Scene {
            robots: &state.robots,
            ball: state.ball.as_ref(),
            ball_tracked: state.ball_tracked,
            field: &state.field,
            ball_radius: model.radius,
        };
        let camera = camera_mut(&mut state.cameras, frame.camera)?;
        camera.on_frame(frame, &scene, cfg).then_some(frame.camera)
    });
    forget_silent_cameras(&mut state.cameras, cfg.camera_timeout);

    let newest = state.cameras.iter().filter(|camera| camera.has_frame()).map(Camera::time).max();
    state.time = state.time.max(newest.unwrap_or(state.time));
    let time = state.time;

    for team in TeamColor::BOTH {
        let robots = &mut state.robots[team.index()];
        robots.clear();
        for id in RobotId::all() {
            let trackers = state.cameras.iter().filter_map(|camera| camera.robot(team, id));
            if let Some(robot) = robot::merge(trackers, time, &cfg.robot) {
                robots.insert(id, robot);
            }
        }
    }

    let mut merged = merge_ball(state, time, frame_camera, cfg);

    let mut event = None;
    if let (Some(merged), Some(id)) = (&merged, frame_camera)
        && let Some(index) = state.cameras.iter().position(|camera| camera.id == id)
        && state.cameras[index].history.push(merged, &state.robots, &cfg.kick.detect)
    {
        let histories = state.cameras.iter().map(|camera| &camera.history);
        event = kick::detect::detect(
            &state.cameras[index].history,
            histories,
            &mut state.slow_kick,
            &cfg.kick.detect,
        );
    }

    let ctx =
        kick::Ctx { time, model: &model, field: &state.field, cameras: &state.calibrations, cfg: &cfg.kick };
    let raw = merged.as_ref().and_then(|merged| merged.raw.as_ref());
    let fit = state.kicks.update(event.as_ref(), raw, &state.robots, &ctx);

    // Only with a new frame: a packet that is not taken must change nothing.
    if let (Some(before), Some(fit), Some(_)) = (&merged, &fit, frame_camera) {
        for picked in &before.trackers {
            if let Some(camera) = state.cameras.iter_mut().find(|camera| camera.id == picked.camera) {
                camera.follow_kick(picked.tracker, fit, &model);
            }
        }
        // The trackers of the other cameras are carried to now with what they have just
        // learnt.
        merged = merge_ball(state, time, frame_camera, cfg);
    }

    state.ball_tracked = merged.is_some();
    state.ball = match (&merged, &state.ball) {
        (Some(merged), _) => Some(seen_ball(merged, fit.as_ref(), &model, time)),
        // A ball that was in the air when it was lost has come down by now, somewhere. Where
        // it was last seen is the best guess there is.
        (None, Some(last)) => Some(BallState {
            position: last.position.truncate().extend(0.0),
            last_seen: last.last_seen,
            ..Default::default()
        }),
        (None, None) => None,
    };
    if let Some(ball) = &state.ball {
        state.kicks.remember(ball, time);
    }

    state.frame_id += 1;
    out.id = state.frame_id;
    out.time = time;
    out.ball = state.ball;
    out.robots = state.robots;
    out.field = state.field;
    out.ball_model = model;

    show(state, event.as_ref(), fit.as_ref(), &model, cfg);
}

/// The ball while the cameras see it.
fn seen_ball(
    merged: &ball::MergedBall,
    fit: Option<&KickFit>,
    model: &BallModel,
    time: Timestamp,
) -> BallState {
    let on_ground = merged.position.extend(0.0);
    let Some(fit) = fit else {
        // Without a kick to explain it, the ball is taken to roll.
        return BallState {
            position: on_ground,
            velocity: merged.velocity.extend(0.0),
            spin: merged.velocity / model.radius,
            last_seen: merged.last_seen,
        };
    };
    // The fit knows how the ball moves, and where it is while it flies. On the ground the
    // trackers know better where it is: they are not tied to one straight line.
    let mut ball = fit.state_at(model, time);
    if !base::ball::is_flying(&ball, model) {
        ball.position = on_ground;
    }
    ball.last_seen = merged.last_seen;
    ball
}

fn merge_ball(
    state: &State,
    time: Timestamp,
    frame_camera: Option<u32>,
    cfg: &Config,
) -> Option<ball::MergedBall> {
    let views = state
        .cameras
        .iter()
        .map(|camera| camera.balls(kick::camera_position(&state.calibrations, camera.id)));
    ball::merge(views, time, state.ball.as_ref(), frame_camera, &cfg.ball)
}

fn on_geometry(state: &mut State, geometry: &Geometry, cfg: &Config) {
    if state.field != geometry.field {
        log::info!(
            "field is {:.0} by {:.0} mm",
            2.0 * geometry.field.half_length(),
            2.0 * geometry.field.half_width()
        );
    }
    state.field = geometry.field;
    if state.hints != geometry.ball && !base::ball::usable(&cfg.ball_model.with_hints(&geometry.ball)) {
        log::warn!("the ball model that vision sends does not describe a ball; it is not used");
    }
    state.hints = geometry.ball;
    // One vision computer knows only its own cameras, so a packet replaces what it names
    // and leaves the rest.
    for calibration in &geometry.cameras {
        match state.calibrations.iter().position(|known| known.camera == calibration.camera) {
            Some(known) => state.calibrations[known] = *calibration,
            None if state.calibrations.push(*calibration) => {}
            None => log::warn!("camera {}: no room for its calibration", calibration.camera),
        }
    }
}

/// The camera with this id, new if it is not known yet. `None` when there is no room for
/// another one.
fn camera_mut(cameras: &mut FixedVec<Camera, MAX_CAMERAS>, id: u32) -> Option<&mut Camera> {
    let index = match cameras.binary_search_by_key(&id, |camera| camera.id) {
        Ok(index) => index,
        Err(index) => {
            if !cameras.insert(index, Camera::new(id)) {
                log::warn!("camera {id}: more cameras than vision has room for");
                return None;
            }
            log::info!("camera {id} is new");
            index
        }
    };
    Some(&mut cameras[index])
}

/// Drops the cameras that have sent nothing for `timeout`, measured against the camera heard
/// from last: time only passes here when a packet comes in.
fn forget_silent_cameras(cameras: &mut FixedVec<Camera, MAX_CAMERAS>, timeout: Duration) {
    let Some(newest) = cameras.iter().map(Camera::arrival).max() else {
        return;
    };
    cameras.retain(|camera| {
        let silent = newest - camera.arrival() > timeout;
        if silent {
            log::warn!("camera {} is silent", camera.id);
        }
        !silent
    });
}

fn show(state: &State, event: Option<&KickEvent>, fit: Option<&KickFit>, model: &BallModel, cfg: &Config) {
    let time = state.time;
    record::layer("trackers", || {
        for camera in &state.cameras {
            camera.draw(time, state.field.robot_radius, cfg);
        }
    });
    if let Some(event) = event {
        log::debug!(
            "{} kick by {} {} at ({:.0}, {:.0})",
            if event.fast { "fast" } else { "slow" },
            event.team,
            event.robot,
            event.position.x,
            event.position.y
        );
        draw::circle(event.position, 60.0, Color::RED);
    }
    if let Some(fit) = fit {
        record::layer("kick", || {
            // The next two seconds of the fitted path, as the ground sees it.
            let path = (0..=40).map(|step| {
                let at = time + Duration::from_millis(50) * i64::from(step);
                fit.state_at(model, at).position.truncate()
            });
            draw::polyline(path, Color::PINK);
            draw::circle(fit.kick.position.truncate(), 40.0, Color::PINK);
        });
        plot!("kick fit error [mm]", fit.error as f32);
    }
    if let Some(ball) = &state.ball {
        plot!("ball speed [mm/s]", ball.velocity.truncate().length());
        plot!("ball height [mm]", ball.position.z);
        plot!("ball unseen [ms]", (time - ball.last_seen).as_millis_f32());
    }
    plot!("cameras", state.cameras.len() as f32);
}

/// The estimators that follow the current kick.
pub fn kicks(state: &State) -> &Kicks {
    &state.kicks
}

/// Where the camera with this id hangs, if vision has been told.
pub fn camera_position(state: &State, id: u32) -> Option<Vec3> {
    kick::camera_position(&state.calibrations, id)
}
