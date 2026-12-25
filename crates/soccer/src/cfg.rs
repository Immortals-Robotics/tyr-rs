//! Everything that can be tuned in the AI. Each part keeps its own values beside its code, in
//! a struct called `Cfg`; this is where they meet.

use base::{Duration, MAX_ROBOTS};
use config::Config as ConfigDerive;
use nav::traj::Profile;

use crate::{know, script, skills, tactics};

#[derive(ConfigDerive, Clone, Copy, PartialEq, Debug)]
pub struct Config {
    pub nav: nav::Config,
    /// How far ahead of the newest vision frame the AI plans: the time from a camera frame to
    /// the moment a command made from it moves the robot, without the time the frame waits for
    /// a tick
    #[config(default = Duration::from_millis(125), range = Duration::ZERO..=Duration::from_millis(500))]
    pub prediction: Duration,
    /// What leaving a required role empty costs in the role assignment, per unit of the
    /// role's importance
    #[config(default = Duration::from_secs(30), range = Duration::ZERO..=Duration::from_secs(600))]
    pub unfilled_penalty: Duration,
    /// How much cheaper a robot's current role is for it than the same role is for another
    /// robot, so that two robots do not swap for a small gain
    #[config(default = Duration::from_millis(200), range = Duration::ZERO..=Duration::from_secs(5))]
    pub stickiness: Duration,
    /// The same for the two ball placers, where a swap restarts the placement
    #[config(default = Duration::from_millis(1000), range = Duration::ZERO..=Duration::from_secs(5))]
    pub placer_stickiness: Duration,
    /// Mark opponents while the game is stopped and the ball is in our half
    #[config(default = true)]
    pub mark_in_stop: bool,
    pub profiles: Profiles,
    /// What each robot has, by pattern id
    #[config(default = [RobotCaps::default(); MAX_ROBOTS])]
    pub robots: [RobotCaps; MAX_ROBOTS],
    pub know: know::Cfg,
    pub skills: skills::Cfg,
    pub tactics: tactics::Cfg,
    pub script: script::Cfg,
    /// How we take our free kicks
    pub plays: playbook::Playbook,
}

/// The four speeds robots drive at.
#[derive(ConfigDerive, Clone, Copy, PartialEq, Debug)]
pub struct Profiles {
    /// For fine work next to the ball
    #[config(default = Profile { speed: 500.0, accel: 1800.0 })]
    pub slow: Profile,
    /// While the game is stopped
    #[config(default = Profile { speed: 1000.0, accel: 2400.0 })]
    pub calm: Profile,
    /// For nearly everything
    #[config(default = Profile { speed: 3300.0, accel: 4000.0 })]
    pub normal: Profile,
    /// For a dive or a one-touch, where arriving late is worse than arriving roughly
    #[config(default = Profile { speed: 4000.0, accel: 4500.0 })]
    pub fast: Profile,
}

/// What one robot is built with.
#[derive(ConfigDerive, Clone, Copy, PartialEq, Debug)]
pub struct RobotCaps {
    /// Has a working dribbler
    #[config(default = true)]
    pub dribbler: bool,
    /// Has a working flat kicker
    #[config(default = true)]
    pub flat_kick: bool,
    /// Has a working chip kicker
    #[config(default = true)]
    pub chip_kick: bool,
    /// Its shell is 3D-printed and too soft to receive a pass
    #[config(default = false)]
    pub printed: bool,
    /// Distance from the centre to the dribbler bar. Zero takes it from the robot radius
    #[config(default = 75.0, unit = "mm", range = 0.0..=90.0, step = 1.0)]
    pub center_to_dribbler: f32,
}

impl RobotCaps {
    /// Distance from the centre to the flat front of a robot of `radius`, mm.
    pub fn front(&self, radius: f32) -> f32 {
        // The share of the radius that the default robot has.
        const DEFAULT_SHARE: f32 = 75.0 / 90.0;
        let front =
            if self.center_to_dribbler > 0.0 { self.center_to_dribbler } else { radius * DEFAULT_SHARE };
        front.clamp(0.0, radius.max(0.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_front_is_never_outside_the_robot() {
        let caps = RobotCaps { center_to_dribbler: 85.0, ..RobotCaps::default() };
        assert_eq!(caps.front(90.0), 85.0);
        assert_eq!(caps.front(80.0), 80.0);
        let unset = RobotCaps { center_to_dribbler: 0.0, ..RobotCaps::default() };
        assert_eq!(unset.front(90.0), 75.0);
        assert_eq!(unset.front(-1.0), 0.0);
    }

    #[test]
    fn defaults_load() {
        let (cfg, problems) = config::from_text::<Config>("");
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(cfg, Config::default());
        assert_eq!(cfg.profiles.normal.speed, 3300.0);
        let (cfg, problems) = config::from_text::<Config>("profiles.fast.speed = 3500");
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(cfg.profiles.fast, Profile { speed: 3500.0, accel: 4500.0 });
    }

    /// The GUI does not link this crate: its editor for plays finds them, and the pace that a play
    /// is drawn at, by these names and defaults, in `tyr_gui::panes::plays::file`.
    #[test]
    fn the_plays_are_where_the_gui_looks_for_them() {
        let schema = config::schema::<Config>();
        for name in ["plays.enabled", "plays.list"] {
            assert!(schema.iter().any(|entry| entry.path == name), "{name}");
        }
        let text = "profiles.normal = { speed = 3300.0, accel = 4000.0 }\nscript.kicker_delay = \"250ms\"";
        let (cfg, problems) = config::from_text::<Config>(text);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(cfg, Config::default());
    }
}
