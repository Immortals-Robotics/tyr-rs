//! What a skill decides for one robot in one tick.

use base::msg::{Dribbler, Kick};
use base::{Angle, Vec2};
use nav::traj::Profile;
use nav::{Move, Request};

use crate::ctx::Me;

/// The outcome of a tactic for one robot: where to drive, where to face, and what the kicker
/// and the dribbler do. Starts as "stand still" and is filled in by one skill.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Order {
    /// Send a halt: motors off. Wins over everything else here.
    pub halt: bool,
    pub drive: Request,
    pub face: Angle,
    pub kick: Kick,
    pub dribbler: Option<Dribbler>,
}

impl Order {
    /// Stand where you are, facing where you were last told to.
    pub fn new(me: &Me) -> Self {
        Self { halt: false, drive: Request::default(), face: me.facing, kick: Kick::None, dribbler: None }
    }

    /// Motors off.
    pub fn halt(&mut self, me: &Me) {
        *self = Self { halt: true, face: me.angle, ..Self::new(me) };
    }

    /// Drive to `target`, avoiding everything the game state asks for. The returned move is
    /// there to switch individual obstacles off or on.
    pub fn go(&mut self, target: Vec2, profile: Profile) -> &mut Move {
        self.drive = Request::Move(Move::to(target, profile));
        match &mut self.drive {
            Request::Move(order) => order,
            Request::Brake { .. } => unreachable!("set to a move on the line above"),
        }
    }

    /// Brake to rest with `accel` mm/s², ignoring obstacles.
    pub fn brake(&mut self, accel: f32) {
        self.drive = Request::Brake { accel };
    }

    /// Face `target` from where the robot is. A target on top of the robot keeps the facing.
    pub fn look_at(&mut self, me: &Me, target: Vec2) {
        let to_target = target - me.position;
        if to_target.length_squared() > 1e-6 {
            self.face = Angle::from_vec(to_target);
        }
    }

    pub fn dribble(&mut self, speed: f32, force: f32) {
        self.dribbler = (speed > 0.0).then_some(Dribbler { speed, force });
    }

    /// The target of the move, if the robot is told to move.
    pub fn target(&self) -> Option<Vec2> {
        match self.drive {
            Request::Move(order) if !self.halt => Some(order.target),
            _ => None,
        }
    }
}
