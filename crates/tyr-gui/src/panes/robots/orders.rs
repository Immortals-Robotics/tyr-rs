//! What the pane makes a robot do, without the window: the order a person puts together for
//! each robot, the raw command of a robot on the bench, and who is held.
//!
//! Three rules keep a robot from doing what nobody asks for at that moment:
//!
//! - Everything a person sets up is kept per robot, so choosing another robot never gives it
//!   what the one before it was told.
//! - A robot is taken over standing still. It gets another order only when that is sent.
//! - A robot on the bench moves and kicks only while a key, a button or a stick is worked. What the
//!   window repeats to the stack is made again from the input in every frame, and
//!   [`Hands::settle`] halts every robot on the bench whose controls were not worked in that
//!   frame, for whatever reason.

use std::time::Instant;

use base::msg::{Aim, Dribbler, Facing, Kick, Manual, ManualOrder, RobotCommand};
use base::{Angle, MAX_ROBOTS, Vec2};

use crate::gamepad::{Pad, Reading};
use crate::panes::Robot;

/// The league's limit for the speed of a kicked ball, mm/s.
pub const MAX_KICK: f32 = 6500.0;

/// [`ManualOrder`] without its parameters, and without the bench.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Hold,
    GoTo,
    KickBall,
    OneTouch,
    TurnAndShoot,
    WaitForBall,
    Intercept,
    Capture,
    Dribble,
}

impl Kind {
    pub const ALL: [Self; 9] = [
        Self::Hold,
        Self::GoTo,
        Self::KickBall,
        Self::OneTouch,
        Self::TurnAndShoot,
        Self::WaitForBall,
        Self::Intercept,
        Self::Capture,
        Self::Dribble,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Hold => "Hold still",
            Self::GoTo => "Go to",
            Self::KickBall => "Kick the ball",
            Self::OneTouch => "One touch",
            Self::TurnAndShoot => "Turn and shoot",
            Self::WaitForBall => "Wait for the ball",
            Self::Intercept => "Intercept",
            Self::Capture => "Capture",
            Self::Dribble => "Dribble",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Self::Hold => "Stand still",
            Self::GoTo => "Drive to a point and face a direction or a point",
            Self::KickBall => "Drive to the ball and kick it",
            Self::OneTouch => "Redirect a moving ball",
            Self::TurnAndShoot => "Take the ball, turn with it, then kick",
            Self::WaitForBall => "Receive a pass at a point",
            Self::Intercept => "Get in the way of the moving ball",
            Self::Capture => "Drive to the ball and take it",
            Self::Dribble => "Dribble the ball to a point",
        }
    }

    pub fn has_target(self) -> bool {
        matches!(self, Self::GoTo | Self::WaitForBall | Self::Dribble)
    }

    pub fn has_kick(self) -> bool {
        matches!(self, Self::KickBall | Self::OneTouch | Self::TurnAndShoot)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KickKind {
    None,
    Flat,
    Chip,
}

/// A kick being set up. Both sizes are kept, so that going from one kind to the other and
/// back loses nothing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KickDraft {
    pub kind: KickKind,
    /// mm/s.
    pub speed: f32,
    /// mm.
    pub distance: f32,
}

impl Default for KickDraft {
    fn default() -> Self {
        Self { kind: KickKind::Flat, speed: 3000.0, distance: 1500.0 }
    }
}

impl KickDraft {
    pub fn kick(&self) -> Kick {
        match self.kind {
            KickKind::None => Kick::None,
            KickKind::Flat => Kick::Flat { speed: self.speed },
            KickKind::Chip => Kick::Chip { distance: self.distance },
        }
    }

    fn load(&mut self, kick: Kick) {
        match kick {
            Kick::None => self.kind = KickKind::None,
            Kick::Flat { speed } => (self.kind, self.speed) = (KickKind::Flat, speed),
            Kick::Chip { distance } => (self.kind, self.distance) = (KickKind::Chip, distance),
        }
    }
}

/// An order being put together. A point is `None` until somebody gives one.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Draft {
    pub kind: Kind,
    /// Where to go, wait or dribble to.
    pub target: Option<Vec2>,
    /// Face `facing_point` and not `facing`.
    pub face_a_point: bool,
    pub facing: Angle,
    pub facing_point: Option<Vec2>,
    /// Kick at `aim` and not at the widest gap in the goal.
    pub aim_at_point: bool,
    pub aim: Option<Vec2>,
    pub kick: KickDraft,
}

impl Draft {
    /// The order, or what is missing for it.
    pub fn order(&self) -> Result<ManualOrder, &'static str> {
        let target = self.target.ok_or("Give a target first");
        let aim = match (self.aim_at_point, self.aim) {
            (false, _) => Ok(Aim::OpenGoal),
            (true, Some(point)) => Ok(Aim::Point { point }),
            (true, None) => Err("Give the point to aim at first"),
        };
        let kick = self.kick.kick();
        Ok(match self.kind {
            Kind::Hold => ManualOrder::Hold,
            Kind::GoTo => {
                let facing = match (self.face_a_point, self.facing_point) {
                    (false, _) => Facing::Angle { angle: self.facing },
                    (true, Some(point)) => Facing::Point { point },
                    (true, None) => return Err("Give the point to face first"),
                };
                ManualOrder::GoTo { target: target?, facing }
            }
            Kind::KickBall => ManualOrder::KickBall { aim: aim?, kick },
            Kind::OneTouch => ManualOrder::OneTouch { aim: aim?, kick },
            Kind::TurnAndShoot => ManualOrder::TurnAndShoot { aim: aim?, kick },
            Kind::WaitForBall => ManualOrder::WaitForBall { position: target? },
            Kind::Intercept => ManualOrder::Intercept,
            Kind::Capture => ManualOrder::Capture,
            Kind::Dribble => ManualOrder::Dribble { target: target? },
        })
    }

    /// Takes over an order that the robot has, so that what is edited starts from there.
    fn load(&mut self, order: &ManualOrder) {
        let mut shot = |kind, aim, kick| {
            self.kind = kind;
            self.aim_at_point = aim != Aim::OpenGoal;
            if let Aim::Point { point } = aim {
                self.aim = Some(point);
            }
            self.kick.load(kick);
        };
        match *order {
            ManualOrder::Hold => self.kind = Kind::Hold,
            ManualOrder::GoTo { target, facing } => {
                (self.kind, self.target) = (Kind::GoTo, Some(target));
                match facing {
                    Facing::Angle { angle } => (self.face_a_point, self.facing) = (false, angle),
                    Facing::Point { point } => (self.face_a_point, self.facing_point) = (true, Some(point)),
                }
            }
            ManualOrder::KickBall { aim, kick } => shot(Kind::KickBall, aim, kick),
            ManualOrder::OneTouch { aim, kick } => shot(Kind::OneTouch, aim, kick),
            ManualOrder::TurnAndShoot { aim, kick } => shot(Kind::TurnAndShoot, aim, kick),
            ManualOrder::WaitForBall { position } => {
                (self.kind, self.target) = (Kind::WaitForBall, Some(position));
            }
            ManualOrder::Intercept => self.kind = Kind::Intercept,
            ManualOrder::Capture => self.kind = Kind::Capture,
            ManualOrder::Dribble { target } => (self.kind, self.target) = (Kind::Dribble, Some(target)),
            // Has controls of its own.
            ManualOrder::Bench { .. } => {}
        }
    }
}

/// The controls of one robot on the bench. None of them moves the robot or kicks by itself;
/// that takes an [`Input`].
#[derive(Clone, Debug, PartialEq)]
pub struct Bench {
    pub halt: bool,
    /// While halted: empty the kicker's capacitors too.
    pub discharge: bool,
    /// What the Drive button drives with, mm/s in the robot's own frame.
    pub forward: f32,
    pub left: f32,
    /// How far ahead of its heading the robot is told to face, degrees. It turns for as long
    /// as this is commanded.
    pub turn: f32,
    /// What the keys and a stick that is pushed all the way drive with, mm/s and degrees.
    pub steer_speed: f32,
    pub steer_turn: f32,
    pub dribble: bool,
    pub dribbler: Dribbler,
    pub kick: KickDraft,
}

impl Default for Bench {
    fn default() -> Self {
        Self {
            halt: true,
            discharge: false,
            forward: 300.0,
            left: 0.0,
            turn: 0.0,
            steer_speed: 500.0,
            steer_turn: 20.0,
            dribble: false,
            dribbler: Dribbler { speed: 2000.0, force: 2.0 },
            kick: KickDraft::default(),
        }
    }
}

/// Which way a robot is steered in its own frame, each from -1 to 1: ahead, to its left, and
/// turning to its left.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Steer {
    pub ahead: f32,
    pub left: f32,
    pub turn: f32,
}

/// What a person does to a robot on the bench in this frame. The default is nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Input {
    /// The Drive button is down.
    pub drive: bool,
    /// From the keys or the gamepad.
    pub steer: Steer,
    /// What to kick with, while something that kicks is down.
    pub kick: Kick,
    /// How far a trigger is pulled, 0 to 1.
    pub dribble: f32,
}

impl Bench {
    /// Stops what goes on by itself and lifts nothing: the robot halts until a person
    /// releases it again. A discharge that was asked for goes on.
    pub fn stop(&mut self) {
        self.halt = true;
        self.dribble = false;
    }

    /// Lifts the halt. A discharge ends with it, so that the next halt does not discharge
    /// unasked.
    pub fn release(&mut self) {
        self.halt = false;
        self.discharge = false;
    }

    /// What goes to the robot while a person does `input`.
    pub fn command(&self, input: Input) -> RobotCommand {
        if self.halt {
            return if self.discharge { RobotCommand::HALT_DISCHARGE } else { RobotCommand::HALT };
        }
        let (velocity, turn) = if input.drive {
            (Vec2::new(self.forward, self.left), self.turn)
        } else {
            // A diagonal is as fast as straight ahead.
            let direction = Vec2::new(input.steer.ahead, input.steer.left).clamp_length_max(1.0);
            (direction * self.steer_speed, input.steer.turn * self.steer_turn)
        };
        let dribbler = if input.dribble > 0.0 {
            Some(Dribbler { speed: self.dribbler.speed * input.dribble, ..self.dribbler })
        } else {
            self.dribble.then_some(self.dribbler)
        };
        RobotCommand {
            halt: false,
            velocity,
            // With this at zero, the velocity and the turn are the robot's own.
            angle: Angle::ZERO,
            target_angle: Angle::from_deg(turn),
            kick: input.kick,
            dribbler,
            ..RobotCommand::HALT
        }
    }

    /// What the gamepad asks for.
    fn by_gamepad(&self, reading: &Reading) -> Input {
        let drive = reading.drive();
        let kick = match (reading.south, reading.east) {
            (true, _) => KickKind::Flat,
            (false, true) => KickKind::Chip,
            (false, false) => KickKind::None,
        };
        Input {
            drive: false,
            // Sticks count to the right.
            steer: Steer { ahead: drive.y, left: -drive.x, turn: -reading.turn() },
            kick: KickDraft { kind: kick, ..self.kick }.kick(),
            dribble: reading.dribble(),
        }
    }
}

/// What steers the robot on the bench. A person switches either on, for one robot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Steering {
    Keys,
    /// The gamepad with this [`Pad::id`]. One that was unplugged has to be switched on again.
    Gamepad {
        id: u32,
        /// It was let go since it was switched on. Until then it does nothing, so a stick that is
        /// pushed or a button that is held at that moment does not move the robot.
        ready: bool,
    },
}

/// What a person has set up for one robot.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Hand {
    pub draft: Draft,
    pub bench: Bench,
    /// The order `draft` was last brought in line with.
    synced: Option<ManualOrder>,
}

/// What a person has set up for every robot, and which of them is being worked right now.
#[derive(Clone, Debug, Default)]
pub struct Hands {
    robots: [[Hand; MAX_ROBOTS]; 2],
    /// The robot that is steered, and by what.
    pub steering: Option<(Robot, Steering)>,
    /// The robot that the gamepad steers no longer although nobody switched it off, and why.
    pub gamepad_lost: Option<(Robot, &'static str)>,
    /// The robot on the bench whose command was made in this frame.
    tended: Option<Robot>,
}

/// The order `held` has for a robot.
pub fn order_of(held: &Manual, (team, id): Robot) -> Option<ManualOrder> {
    (held.team == team).then(|| held.orders.get(id).copied()).flatten()
}

pub fn is_on_bench(held: &Manual, robot: Robot) -> bool {
    matches!(order_of(held, robot), Some(ManualOrder::Bench { .. }))
}

/// The team whose robots are held, when that is not `team`. The stack takes orders by hand
/// for one team at a time.
pub fn other_team_held(held: &Manual, team: base::TeamColor) -> Option<base::TeamColor> {
    (!held.orders.is_empty() && held.team != team).then_some(held.team)
}

/// Gives a held robot another order. One of the other team than the robots held so far gives
/// those back first; the controls do not offer that ([`other_team_held`]).
fn put(held: &mut Manual, (team, id): Robot, order: ManualOrder) {
    if held.team != team {
        held.orders.clear();
        held.team = team;
    }
    held.orders.insert(id, order);
}

/// Sends a robot that is held with "go to" to another point, facing as before. `false` when
/// it is not held that way.
pub fn go_there(held: &mut Manual, robot: Robot, point: Vec2) -> bool {
    let Some(ManualOrder::GoTo { facing, .. }) = order_of(held, robot) else { return false };
    put(held, robot, ManualOrder::GoTo { target: point, facing });
    true
}

impl Hands {
    pub fn of(&mut self, (team, id): Robot) -> &mut Hand {
        &mut self.robots[team.index()][id.index()]
    }

    /// Takes a robot over, or back from the bench, standing still. `pose` is where it is, if
    /// that is known: its points start from there and not from where it was held last.
    pub fn hold(&mut self, held: &mut Manual, robot: Robot, pose: Option<(Vec2, Option<Angle>)>) {
        put(held, robot, ManualOrder::Hold);
        let hand = self.of(robot);
        hand.draft = Draft {
            target: pose.map(|(position, _)| position.round()),
            facing: pose.and_then(|(_, angle)| angle).unwrap_or(Angle::ZERO),
            kick: hand.draft.kick,
            ..Draft::default()
        };
        hand.synced = Some(ManualOrder::Hold);
    }

    /// Puts a robot on the bench, halted.
    pub fn put_on_bench(&mut self, held: &mut Manual, robot: Robot) {
        let bench = &mut self.of(robot).bench;
        bench.stop();
        bench.discharge = false;
        let command = bench.command(Input::default());
        put(held, robot, ManualOrder::Bench { command });
    }

    /// Takes robots that the stack has as held by somebody else, each as `on_bench` says:
    /// on the bench and halted, or standing still. A robot of another team than the ones
    /// held here is left, since taking it would give those back.
    /// Each comes with where it is, if that is known.
    pub fn take_over(
        &mut self,
        held: &mut Manual,
        robots: impl Iterator<Item = (Robot, bool, Option<(Vec2, Option<Angle>)>)>,
    ) {
        for (robot, on_bench, pose) in robots {
            if order_of(held, robot).is_some() || other_team_held(held, robot.0).is_some() {
                continue;
            }
            if on_bench {
                self.put_on_bench(held, robot);
            } else {
                self.hold(held, robot, pose);
            }
        }
    }

    pub fn give_back(&mut self, held: &mut Manual, robot: Robot) {
        if held.team == robot.0 {
            held.orders.remove(robot.1);
        }
    }

    /// Sends the order that was put together, if nothing is missing in it. Only for a robot
    /// that is held already.
    pub fn send(&mut self, held: &mut Manual, robot: Robot) {
        let hand = self.of(robot);
        if let (Some(_), Ok(order)) = (order_of(held, robot), hand.draft.order()) {
            hand.synced = Some(order);
            put(held, robot, order);
        }
    }

    /// Brings what is being edited in line with an order that was given elsewhere, such as by
    /// a click on the field.
    pub fn sync(&mut self, held: &Manual, robot: Robot) {
        let order = order_of(held, robot);
        let hand = self.of(robot);
        if let Some(order) = order.filter(|order| hand.synced != Some(*order)) {
            hand.draft.load(&order);
            hand.synced = Some(order);
        }
    }

    /// What the gamepad does to the robot it steers in this frame: nothing unless it was switched
    /// on for this robot, and was let go once since. A gamepad that is gone is switched off.
    pub fn read_gamepad(&mut self, robot: Robot, pad: Option<&Pad>, now: Instant) -> Input {
        let Some((steered, Steering::Gamepad { id, ready })) = &mut self.steering else {
            return Input::default();
        };
        if *steered != robot {
            return Input::default();
        }
        let lost = match pad {
            Some(pad) if pad.id == *id && !pad.is_silent(now) => {
                *ready |= pad.reading.is_neutral();
                let ready = *ready;
                let bench = &self.of(robot).bench;
                return if ready { bench.by_gamepad(&pad.reading) } else { Input::default() };
            }
            Some(pad) if pad.id == *id => "Nothing on the gamepad changed for 5 s, so it is switched off.",
            _ => "The gamepad was disconnected.",
        };
        self.steering = None;
        self.gamepad_lost = Some((robot, lost));
        Input::default()
    }

    /// Commands a robot on the bench for this frame. A robot that is not on the bench gets
    /// nothing.
    pub fn tend(&mut self, held: &mut Manual, robot: Robot, input: Input) {
        if !is_on_bench(held, robot) {
            return;
        }
        let command = self.of(robot).bench.command(input);
        put(held, robot, ManualOrder::Bench { command });
        self.tended = Some(robot);
    }

    /// Ends a frame. Every robot on the bench that nobody tended in it is halted, and stays so
    /// until it is released again. That covers a pane that is hidden, another robot chosen,
    /// a view that is paused, a window without the focus and the emergency stop alike.
    /// `selected` is the robot chosen at the end of the frame.
    pub fn settle(&mut self, held: &mut Manual, selected: Option<Robot>) {
        let tended = self.tended.take().filter(|robot| Some(*robot) == selected);
        let team = held.team;
        for (id, order) in held.orders.iter_mut() {
            if let ManualOrder::Bench { command } = order
                && tended != Some((team, id))
            {
                let bench = &mut self.robots[team.index()][id.index()].bench;
                bench.stop();
                *command = bench.command(Input::default());
            }
        }
        if self.steering.map(|(robot, _)| robot) != tended {
            self.steering = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base::{RobotId, TeamColor};

    const THREE: Robot = (TeamColor::Blue, RobotId::from_index(3));
    const FOUR: Robot = (TeamColor::Blue, RobotId::from_index(4));
    const YELLOW: Robot = (TeamColor::Yellow, RobotId::from_index(3));
    const AHEAD: Input =
        Input { steer: Steer { ahead: 1.0, ..STILL }, drive: false, kick: Kick::None, dribble: 0.0 };
    const STILL: Steer = Steer { ahead: 0.0, left: 0.0, turn: 0.0 };

    fn command(held: &Manual, robot: Robot) -> RobotCommand {
        match order_of(held, robot) {
            Some(ManualOrder::Bench { command }) => command,
            other => panic!("not on the bench: {other:?}"),
        }
    }

    #[test]
    fn robots_that_were_lost_and_taken_over_stand_still_until_they_are_told_again() {
        let (mut hands, mut held) = driven_ahead();
        hands.hold(&mut held, FOUR, None);
        hands.of(FOUR).draft =
            Draft { kind: Kind::GoTo, target: Some(Vec2::new(1000.0, 0.0)), ..Draft::default() };
        hands.send(&mut held, FOUR);
        assert!(matches!(order_of(&held, FOUR), Some(ManualOrder::GoTo { .. })));

        held.orders.clear();
        hands.settle(&mut held, Some(THREE));
        hands.take_over(&mut held, [(THREE, true, None), (FOUR, false, None)].into_iter());
        assert_eq!(order_of(&held, FOUR), Some(ManualOrder::Hold));
        assert_eq!(command(&held, THREE), RobotCommand::HALT);
        assert_eq!(hands.steering, None);
        // Tending the bench as before does not move it: the halt has to be released.
        hands.tend(&mut held, THREE, AHEAD);
        assert_eq!(command(&held, THREE), RobotCommand::HALT);
        // Nor is where it went before one Send away: somebody else may have moved it since.
        hands.sync(&held, FOUR);
        assert_eq!(hands.of(FOUR).draft.target, None);
    }

    #[test]
    fn robots_that_are_taken_over_stand_still_and_stay_on_the_bench() {
        let (mut hands, mut held) = (Hands::default(), Manual::default());
        let robot = |id| (TeamColor::Blue, RobotId::from_index(id));
        let other = (TeamColor::Yellow, RobotId::from_index(1));
        hands.take_over(
            &mut held,
            [(robot(2), false, None), (robot(5), true, None), (other, false, None)].into_iter(),
        );
        assert_eq!((held.team, held.orders.mask()), (TeamColor::Blue, 1 << 2 | 1 << 5));
        assert_eq!(order_of(&held, robot(2)), Some(ManualOrder::Hold));
        assert!(is_on_bench(&held, robot(5)) && command(&held, robot(5)).halt);

        // One that this window drives already goes on as it was.
        hands.of(robot(2)).draft = Draft { target: Some(Vec2::new(100.0, 0.0)), ..Draft::default() };
        hands.send(&mut held, robot(2));
        let driving = order_of(&held, robot(2));
        hands.take_over(&mut held, [(robot(2), false, None), (robot(7), false, None)].into_iter());
        assert_eq!(order_of(&held, robot(2)), driving);
        assert_eq!(held.orders.mask(), 1 << 2 | 1 << 5 | 1 << 7);
    }

    #[test]
    fn robots_of_two_teams_are_not_held_at_once() {
        let (mut hands, mut held) = (Hands::default(), Manual::default());
        assert_eq!(other_team_held(&held, TeamColor::Yellow), None);
        hands.hold(&mut held, THREE, None);
        assert_eq!(other_team_held(&held, TeamColor::Yellow), Some(TeamColor::Blue));
        assert_eq!(other_team_held(&held, TeamColor::Blue), None);
    }

    /// Blue 3 on the bench, released and driven ahead with the keys.
    fn driven_ahead() -> (Hands, Manual) {
        let (mut hands, mut held) = (Hands::default(), Manual::default());
        hands.put_on_bench(&mut held, THREE);
        hands.of(THREE).bench.halt = false;
        hands.steering = Some((THREE, Steering::Keys));
        hands.tend(&mut held, THREE, AHEAD);
        hands.settle(&mut held, Some(THREE));
        assert_eq!(command(&held, THREE).velocity, Vec2::new(500.0, 0.0));
        (hands, held)
    }

    #[test]
    fn every_kind_of_order_is_built_and_read_back() {
        let point = Vec2::new(1200.0, -300.0);
        let kick = Kick::Chip { distance: 2000.0 };
        for order in [
            ManualOrder::Hold,
            ManualOrder::GoTo { target: point, facing: Facing::Angle { angle: Angle::from_deg(33.3) } },
            ManualOrder::GoTo { target: point, facing: Facing::Point { point: Vec2::ZERO } },
            ManualOrder::KickBall { aim: Aim::OpenGoal, kick: Kick::None },
            ManualOrder::OneTouch { aim: Aim::Point { point }, kick },
            ManualOrder::TurnAndShoot { aim: Aim::OpenGoal, kick: Kick::Flat { speed: MAX_KICK } },
            ManualOrder::WaitForBall { position: point },
            ManualOrder::Intercept,
            ManualOrder::Capture,
            ManualOrder::Dribble { target: point },
        ] {
            let mut draft = Draft::default();
            draft.load(&order);
            assert_eq!(draft.order(), Ok(order));
        }
    }

    #[test]
    fn an_order_without_its_point_is_not_sent() {
        let (mut hands, mut held) = (Hands::default(), Manual::default());
        hands.hold(&mut held, THREE, None);
        for kind in Kind::ALL {
            hands.of(THREE).draft.kind = kind;
            hands.of(THREE).draft.aim_at_point = true;
            let complete = !kind.has_target() && !kind.has_kick();
            assert_eq!(hands.of(THREE).draft.order().is_ok(), complete, "{kind:?}");
        }
        hands.of(THREE).draft.kind = Kind::GoTo;
        hands.send(&mut held, THREE);
        assert_eq!(order_of(&held, THREE), Some(ManualOrder::Hold));
    }

    #[test]
    fn a_robot_is_taken_over_standing_still_where_it_is() {
        let (mut hands, mut held) = (Hands::default(), Manual::default());
        let here = Vec2::new(500.4, 700.0);
        hands.of(THREE).draft.kind = Kind::GoTo;
        hands.of(THREE).draft.target = Some(Vec2::new(-4000.0, 0.0));
        hands.hold(&mut held, THREE, Some((here, Some(Angle::from_deg(90.0)))));
        assert_eq!(order_of(&held, THREE), Some(ManualOrder::Hold));
        let draft = &hands.of(THREE).draft;
        assert_eq!((draft.kind, draft.target), (Kind::Hold, Some(Vec2::new(500.0, 700.0))));
        assert_eq!(draft.facing, Angle::from_deg(90.0));
    }

    #[test]
    fn what_is_being_edited_does_nothing_until_it_is_sent() {
        let (mut hands, mut held) = (Hands::default(), Manual::default());
        hands.send(&mut held, THREE);
        assert!(held.orders.is_empty(), "a robot nobody holds takes no order");
        hands.hold(&mut held, THREE, Some((Vec2::ZERO, None)));
        hands.of(THREE).draft.kind = Kind::Intercept;
        hands.sync(&held, THREE);
        hands.settle(&mut held, Some(THREE));
        assert_eq!(order_of(&held, THREE), Some(ManualOrder::Hold));
        assert_eq!(hands.of(THREE).draft.kind, Kind::Intercept, "the edit is kept");
        hands.send(&mut held, THREE);
        assert_eq!(order_of(&held, THREE), Some(ManualOrder::Intercept));
    }

    #[test]
    fn a_click_on_the_field_moves_only_a_robot_that_goes_somewhere() {
        let (mut hands, mut held) = (Hands::default(), Manual::default());
        let point = Vec2::new(10.0, 20.0);
        assert!(!go_there(&mut held, THREE, point));
        hands.hold(&mut held, THREE, Some((Vec2::ZERO, Some(Angle::from_deg(45.0)))));
        assert!(!go_there(&mut held, THREE, point));
        hands.of(THREE).draft.kind = Kind::GoTo;
        hands.send(&mut held, THREE);
        assert!(!go_there(&mut held, YELLOW, point), "the other team's 3");
        assert!(go_there(&mut held, THREE, point));
        let facing = Facing::Angle { angle: Angle::from_deg(45.0) };
        assert_eq!(order_of(&held, THREE), Some(ManualOrder::GoTo { target: point, facing }));
        // The numbers in the pane follow.
        hands.sync(&held, THREE);
        assert_eq!(hands.of(THREE).draft.target, Some(point));
    }

    #[test]
    fn holding_the_other_team_gives_the_first_one_back() {
        let (mut hands, mut held) = (Hands::default(), Manual::default());
        hands.hold(&mut held, THREE, None);
        hands.hold(&mut held, FOUR, None);
        assert_eq!(held.orders.mask(), 0b11000);
        hands.hold(&mut held, YELLOW, None);
        assert_eq!((held.team, held.orders.mask()), (TeamColor::Yellow, 0b01000));
        hands.give_back(&mut held, THREE);
        assert_eq!(held.orders.mask(), 0b01000, "blue 3 is not yellow 3");
        hands.give_back(&mut held, YELLOW);
        assert!(held.orders.is_empty());
    }

    #[test]
    fn steering_makes_a_velocity_in_the_robots_own_frame() {
        let mut bench = Bench { halt: false, steer_speed: 1000.0, steer_turn: 30.0, ..Bench::default() };
        let go = |ahead: f32, left: f32, turn: f32| {
            let command = bench.command(Input { steer: Steer { ahead, left, turn }, ..Input::default() });
            assert!(!command.halt && command.angle == Angle::ZERO && command.kick == Kick::None);
            (command.velocity, command.target_angle.deg().round())
        };
        assert_eq!(go(0.0, 0.0, 0.0), (Vec2::ZERO, 0.0));
        assert_eq!(go(1.0, 0.0, 0.0), (Vec2::new(1000.0, 0.0), 0.0));
        assert_eq!(go(-0.5, 0.0, 0.0), (Vec2::new(-500.0, 0.0), 0.0));
        assert_eq!(go(0.0, 1.0, 1.0), (Vec2::new(0.0, 1000.0), 30.0));
        assert_eq!(go(0.0, -1.0, -1.0), (Vec2::new(0.0, -1000.0), -30.0));
        let (diagonal, _) = go(1.0, 1.0, 0.0);
        assert!((diagonal.length() - 1000.0).abs() < 0.1 && diagonal.x > 0.0 && diagonal.y > 0.0);
        bench.halt = true;
        assert_eq!(bench.command(AHEAD), RobotCommand::HALT);
    }

    #[test]
    fn numbers_move_and_kick_only_while_their_button_is_down() {
        let bench = Bench { halt: false, forward: 200.0, left: -100.0, turn: 10.0, ..Bench::default() };
        let still = bench.command(Input::default());
        assert_eq!((still.velocity, still.target_angle, still.kick), (Vec2::ZERO, Angle::ZERO, Kick::None));
        let drive = bench.command(Input { drive: true, ..Input::default() });
        assert_eq!((drive.velocity, drive.kick), (Vec2::new(200.0, -100.0), Kick::None));
        assert_eq!(drive.target_angle, Angle::from_deg(10.0));
        let kick = bench.command(Input { kick: bench.kick.kick(), ..Input::default() });
        assert_eq!((kick.velocity, kick.kick), (Vec2::ZERO, Kick::Flat { speed: 3000.0 }));
    }

    #[test]
    fn a_discharge_goes_only_with_a_halt() {
        let mut bench = Bench { discharge: true, ..Bench::default() };
        assert_eq!(bench.command(AHEAD), RobotCommand::HALT_DISCHARGE);
        bench.halt = false;
        let command = bench.command(AHEAD);
        assert!(!command.halt && !command.discharge);
    }

    #[test]
    fn releasing_the_keys_stops_the_robot() {
        let (mut hands, mut held) = driven_ahead();
        hands.tend(&mut held, THREE, Input::default());
        hands.settle(&mut held, Some(THREE));
        let command = command(&held, THREE);
        assert_eq!((command.halt, command.velocity), (false, Vec2::ZERO));
        assert_eq!(hands.steering, Some((THREE, Steering::Keys)), "the keys may go on");
    }

    #[test]
    fn choosing_another_robot_halts_the_one_before_and_moves_none() {
        let (mut hands, mut held) = driven_ahead();
        hands.put_on_bench(&mut held, FOUR);
        // The key is still down when the other robot is chosen.
        hands.tend(&mut held, FOUR, AHEAD);
        hands.settle(&mut held, Some(FOUR));
        assert_eq!(command(&held, THREE), RobotCommand::HALT);
        assert_eq!(command(&held, FOUR), RobotCommand::HALT, "it was not released yet");
        assert_eq!(hands.steering, None);
        // Back again: it stays halted.
        hands.tend(&mut held, THREE, AHEAD);
        hands.settle(&mut held, Some(THREE));
        assert_eq!(command(&held, THREE), RobotCommand::HALT);
    }

    #[test]
    fn a_robot_that_nobody_tends_is_halted_in_the_same_frame() {
        // The pane is hidden, the view is not live, the window lost the focus.
        let (mut hands, mut held) = driven_ahead();
        hands.of(THREE).bench.dribble = true;
        hands.settle(&mut held, Some(THREE));
        assert_eq!(command(&held, THREE), RobotCommand::HALT);
        assert!(hands.steering.is_none() && !hands.of(THREE).bench.dribble);

        // Another robot was chosen after this one had its command.
        for selected in [None, Some(FOUR)] {
            let (mut hands, mut held) = driven_ahead();
            hands.tend(&mut held, THREE, AHEAD);
            hands.settle(&mut held, selected);
            assert_eq!(command(&held, THREE), RobotCommand::HALT);
        }
    }

    #[test]
    fn a_robot_that_was_given_back_is_not_driven_on() {
        let (mut hands, mut held) = driven_ahead();
        held.orders.clear();
        hands.tend(&mut held, THREE, AHEAD);
        hands.settle(&mut held, Some(THREE));
        assert!(held.orders.is_empty() && hands.steering.is_none());
        // And on the bench again it starts halted.
        hands.put_on_bench(&mut held, THREE);
        assert_eq!(command(&held, THREE), RobotCommand::HALT);
    }

    #[test]
    fn orders_that_the_ai_carries_out_go_on_without_the_pane() {
        let (mut hands, mut held) = (Hands::default(), Manual::default());
        hands.hold(&mut held, THREE, Some((Vec2::ZERO, None)));
        hands.of(THREE).draft.kind = Kind::Capture;
        hands.send(&mut held, THREE);
        hands.settle(&mut held, None);
        assert_eq!(order_of(&held, THREE), Some(ManualOrder::Capture));
    }

    /// A gamepad with the left stick pushed away from the person and to the right, the right
    /// one to the right, a trigger half pulled and both buttons down.
    fn worked_pad(heard: Instant) -> Pad {
        let reading = Reading {
            left: Vec2::new(0.6, 0.8),
            right: Vec2::new(1.0, 0.3),
            trigger: 0.59,
            south: true,
            east: true,
            start: false,
        };
        Pad { id: 7, name: "pad".into(), reading, heard }
    }

    /// Blue 3 on the bench with its halt released and the gamepad switched on for it.
    fn with_gamepad() -> Hands {
        let mut hands = Hands::default();
        hands.of(THREE).bench.release();
        hands.steering = Some((THREE, Steering::Gamepad { id: 7, ready: false }));
        hands
    }

    #[test]
    fn a_gamepad_steers_the_way_it_is_pushed() {
        let now = Instant::now();
        let (mut hands, pad) = (with_gamepad(), worked_pad(now));
        hands.steering = Some((THREE, Steering::Gamepad { id: 7, ready: true }));
        let input = hands.read_gamepad(THREE, Some(&pad), now);
        let bench = Bench { steer_speed: 1000.0, steer_turn: 30.0, ..hands.of(THREE).bench.clone() };
        let command = bench.command(input);
        // To the right is to the robot's right, which is negative.
        assert!((command.velocity - Vec2::new(800.0, -600.0)).length() < 0.1, "{:?}", command.velocity);
        assert!((command.target_angle.deg() + 30.0).abs() < 0.1, "{:?}", command.target_angle);
        assert_eq!(command.kick, Kick::Flat { speed: 3000.0 }, "the flat kick wins");
        let dribbler = command.dribbler.unwrap();
        assert!((dribbler.speed - 1000.0).abs() < 1.0 && dribbler.force == 2.0, "{dribbler:?}");

        let chip = Reading { south: false, ..pad.reading };
        let command = bench.command(bench.by_gamepad(&chip));
        assert_eq!(command.kick, Kick::Chip { distance: 1500.0 });
        let nothing = bench.by_gamepad(&Reading::default());
        assert_eq!(nothing, Input::default());
        assert_eq!(hands.read_gamepad(FOUR, Some(&pad), now), Input::default(), "only the robot it is for");
    }

    #[test]
    fn a_gamepad_does_nothing_until_it_was_let_go_once() {
        let now = Instant::now();
        let (mut hands, mut pad) = (with_gamepad(), worked_pad(now));
        assert_eq!(hands.read_gamepad(THREE, Some(&pad), now), Input::default());
        // Only a button is still down.
        pad.reading = Reading { south: true, ..Reading::default() };
        assert_eq!(hands.read_gamepad(THREE, Some(&pad), now), Input::default());
        pad.reading = Reading::default();
        assert_eq!(hands.read_gamepad(THREE, Some(&pad), now), Input::default());
        pad.reading = worked_pad(now).reading;
        assert_ne!(hands.read_gamepad(THREE, Some(&pad), now), Input::default());
    }

    #[test]
    fn a_gamepad_that_is_gone_is_switched_off_and_stays_off() {
        let now = Instant::now();
        let pad = worked_pad(now);
        let another = Pad { id: 8, ..pad.clone() };
        let later = now + std::time::Duration::from_secs(5);
        for (now, there) in [(now, None), (now, Some(&another)), (later, Some(&pad))] {
            let mut hands = with_gamepad();
            hands.steering = Some((THREE, Steering::Gamepad { id: 7, ready: true }));
            assert_eq!(hands.read_gamepad(THREE, there, now), Input::default());
            assert_eq!(hands.steering, None);
            assert!(hands.gamepad_lost.is_some_and(|(robot, _)| robot == THREE));
            let pad = Pad { heard: now, ..pad.clone() };
            assert_eq!(hands.read_gamepad(THREE, Some(&pad), now), Input::default(), "it came back");
        }
        // One that nobody touches may be silent for as long as it likes.
        let mut hands = with_gamepad();
        let idle = Pad { reading: Reading::default(), ..pad };
        hands.read_gamepad(THREE, Some(&idle), later);
        assert_eq!(hands.steering, Some((THREE, Steering::Gamepad { id: 7, ready: true })));
    }
}
