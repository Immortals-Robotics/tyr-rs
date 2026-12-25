//! What the robot on the ball should do with it, and how much it costs each robot to be
//! that robot.

use base::geom::Segment;
use base::msg::Kick;
use base::{Angle, Duration, FixedVec, MAX_ROBOTS, Record, RobotId, Timestamp, Vec2};
use config::Config as ConfigDerive;
use record::{Color, draw};

use crate::ctx::{Ctx, Me, reach_time};
use crate::know::open_angle::{self, CenterFilter, OpenAngle};
use crate::know::{intercept, kicker_opp, zones};
use crate::role::Role;

#[derive(ConfigDerive, Clone, PartialEq, Debug)]
pub struct Cfg {
    /// A ball slower than this costs the time to drive to it, a faster one the time until it
    /// can be met
    #[config(default = 300.0, unit = "mm/s", range = 0.0..=2000.0, step = 50.0)]
    pub static_ball_speed: f32,
    /// What it costs to make a robot the attacker that lacks the flat or the chip kicker
    #[config(default = Duration::from_secs(5), range = Duration::ZERO..=Duration::from_secs(20))]
    pub no_kick_penalty: Duration,
    /// What it costs to make a robot without a dribbler the attacker
    #[config(default = Duration::from_millis(100), range = Duration::ZERO..=Duration::from_secs(5))]
    pub no_dribbler_penalty: Duration,
    /// Speed of a shot at the goal. The rules allow 6500
    #[config(default = 6000.0, unit = "mm/s", range = 0.0..=6500.0, step = 100.0)]
    pub shot_speed: f32,
    /// Speed of a flat pass
    #[config(default = 4000.0, unit = "mm/s", range = 0.0..=6500.0, step = 100.0)]
    pub pass_speed: f32,
    /// How far a pass is chipped to its first touchdown when an opponent blocks its way
    #[config(default = 312.0, unit = "mm", range = 0.0..=6000.0, step = 10.0)]
    pub pass_chip_distance: f32,
    /// How far the ball is chipped out of our half when an opponent is in its way
    #[config(default = 1631.0, unit = "mm", range = 0.0..=6000.0, step = 10.0)]
    pub clear_chip_distance: f32,
    /// Pass rather than shoot when the goal is less open than this
    #[config(default = Angle::from_deg(4.0), range = 0.0..=60.0, step = 0.5)]
    pub pass_below_open_angle: Angle,
    /// Aim at the middle of the gap when it is wider than this, else at the middle of the
    /// goal
    #[config(default = Angle::from_deg(1.0), range = 0.0..=20.0, step = 0.1)]
    pub aim_at_open_angle: Angle,
    /// Shoot rather than pass when an opponent is closer to the ball than this
    #[config(default = 150.0, unit = "mm", range = 0.0..=2000.0, step = 10.0)]
    pub pressure_distance: f32,
    /// A team mate can receive when it is closer than this to where it is going
    #[config(default = 1000.0, unit = "mm", range = 0.0..=5000.0, step = 50.0)]
    pub receiver_reached_distance: f32,
    /// A pass goes at least this far
    #[config(default = 1000.0, unit = "mm", range = 0.0..=5000.0, step = 50.0)]
    pub min_pass_distance: f32,
    /// No pass goes towards our own goal: the most the cosine of the angle between the two
    /// directions may be
    #[config(default = 0.85, range = -1.0..=1.0, step = 0.01)]
    pub max_own_goal_cos: f32,
    /// How long passing has to look better than shooting, or the other way round, before the
    /// attacker changes its mind
    #[config(default = Duration::from_millis(480), range = Duration::ZERO..=Duration::from_secs(3))]
    pub hold: Duration,
    /// An opponent closer than this to the way of a pass blocks it
    #[config(default = 150.0, unit = "mm", range = 0.0..=500.0, step = 10.0)]
    pub pass_blocker_radius: f32,
    /// An opponent closer than this to the way to the goal blocks a clearance
    #[config(default = 90.0, unit = "mm", range = 0.0..=500.0, step = 10.0)]
    pub shot_blocker_radius: f32,
    /// The kicker is armed for a shot only when the robot is closer to the ball than this
    #[config(default = 400.0, unit = "mm", range = 100.0..=3000.0, step = 50.0)]
    pub arm_distance: f32,
}

/// What to do with the ball.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Decision {
    /// Where the ball should go.
    pub target: Vec2,
    pub kick: Kick,
    /// The target is a team mate, not the goal.
    pub is_pass: bool,
}

/// What one robot could do with the ball. The role says which of them it may.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Options {
    pub shot: Decision,
    /// `None` while shooting is better, or nobody can receive.
    pub pass: Option<Decision>,
    /// Get the ball out of our half.
    pub clear: Decision,
}

#[derive(Clone, Copy, Debug)]
pub struct Attack {
    /// Seconds for each of our robots to get to the ball, by id, with a penalty for missing
    /// hardware. `None` for a robot that is not on the field.
    pub costs: [Option<f32>; MAX_ROBOTS],
    /// What each of our robots could do with the ball, by id.
    pub options: [Options; MAX_ROBOTS],
}

impl Attack {
    pub fn cost(&self, id: RobotId) -> Option<f32> {
        self.costs[id.index()]
    }

    /// What robot `id` does with the ball. The arguments are those of [`Role::Attacker`].
    pub fn decision(&self, id: RobotId, defending: bool, allow_passing: bool) -> Decision {
        let options = &self.options[id.index()];
        if defending { options.clear } else { options.pass.filter(|_| allow_passing).unwrap_or(options.shot) }
    }
}

/// What attack knowledge remembers between ticks, about the current attacker only.
#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(C)]
pub struct Memory {
    attacker: Option<RobotId>,
    aim: CenterFilter,
    choice: Choice,
}

/// Passing or shooting, with hysteresis.
#[derive(Record, Clone, Copy, PartialEq, Debug, Default)]
#[repr(C)]
struct Choice {
    passing: bool,
    /// Since when the other one has looked better without a break.
    doubted_since: Option<Timestamp>,
}

impl Choice {
    fn update(&mut self, prefer_pass: bool, now: Timestamp, hold: Duration) {
        if prefer_pass == self.passing {
            self.doubted_since = None;
        } else if now - *self.doubted_since.get_or_insert(now) >= hold {
            *self = Self { passing: prefer_pass, doubted_since: None };
        }
    }
}

/// A team mate that can take a pass.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
struct Receiver {
    id: RobotId,
    /// Where it will be.
    target: Vec2,
    /// How open the goal is from there, radians.
    open: f32,
}

pub fn update(memory: &mut Memory, ctx: &Ctx<'_>, zones: &zones::Zones) -> Attack {
    let cfg = &ctx.cfg.know.attack;
    // The roles are last tick's.
    let attacker = ctx.robot_with_role(|role| matches!(role, Role::Attacker { .. }));
    let new_attacker = memory.attacker != attacker;
    if new_attacker {
        *memory = Memory { attacker, ..Memory::default() };
    }

    let receivers = receivers(ctx, zones);
    let pressed = kicker_opp(ctx, cfg.pressure_distance).is_some();
    let goal = ctx.field.opp_goal();
    let blocked = lane_blocked(ctx, ctx.ball_pos(), goal, cfg.shot_blocker_radius);
    let idle = Decision { target: goal, kick: Kick::None, is_pass: false };

    let mut out = Attack {
        costs: [None; MAX_ROBOTS],
        options: [Options { shot: idle, pass: None, clear: idle }; MAX_ROBOTS],
    };
    for id in ctx.own().ids() {
        let Some(me) = ctx.me(id) else { continue };
        out.costs[id.index()] = Some(cost(ctx, &me));

        let is_attacker = attacker == Some(id);
        let gap = open_angle::to_goal(ctx, ctx.ball_pos(), Some(id));
        let receiver = best_receiver(&receivers, id);
        let prefer_pass = receiver.is_some() && gap.width < cfg.pass_below_open_angle.rad() && !pressed;
        let passing = if is_attacker {
            if new_attacker || receiver.is_none() {
                memory.choice = Choice { passing: prefer_pass, doubted_since: None };
            } else {
                memory.choice.update(prefer_pass, ctx.now, cfg.hold);
            }
            memory.choice.passing
        } else {
            prefer_pass
        };

        let target = if gap.width <= cfg.aim_at_open_angle.rad() {
            // The next gap is another one: do not mix it with this.
            if is_attacker {
                memory.aim = CenterFilter::default();
            }
            goal
        } else {
            let center = if is_attacker { memory.aim.add(gap.center) } else { gap.center };
            aim(ctx, OpenAngle { center, ..gap })
        };
        let near = me.position.distance(ctx.ball_pos()) <= cfg.arm_distance;
        let kick = if near { Kick::Flat { speed: cfg.shot_speed } } else { Kick::None };
        let shot = Decision { target, kick, is_pass: false };
        let chip = Kick::Chip { distance: cfg.clear_chip_distance };
        out.options[id.index()] = Options {
            shot,
            pass: receiver.filter(|_| passing).map(|receiver| pass_to(ctx, receiver.target)),
            clear: if blocked { Decision { target: goal, kick: chip, is_pass: false } } else { shot },
        };
    }

    if let Some(id) = attacker {
        record::plot!("attack/passing", memory.choice.passing);
        for receiver in receivers.iter().filter(|receiver| receiver.id != id) {
            draw::circle(receiver.target, 120.0, record::Style::outline(Color::CYAN, 10.0));
        }
    }
    out
}

/// Seconds for `me` to get to the ball, plus the penalties for what it lacks.
fn cost(ctx: &Ctx<'_>, me: &Me) -> f32 {
    let cfg = &ctx.cfg.know.attack;
    let normal = ctx.cfg.profiles.normal;
    let ball = ctx.ball_pos();

    let mut penalty = Duration::ZERO;
    if !me.caps.flat_kick || !me.caps.chip_kick {
        penalty += cfg.no_kick_penalty;
    }
    if !me.caps.dribbler {
        penalty += cfg.no_dribbler_penalty;
    }

    let plan = if ctx.ball_speed() < cfg.static_ball_speed {
        None
    } else {
        let to_ball = ball - me.position;
        let facing = if to_ball.length_squared() > 1.0 { Angle::from_vec(to_ball) } else { me.angle };
        intercept::find_plan(ctx, me, facing, normal, None)
    };
    let time = plan.map_or_else(|| reach_time(me.position, me.velocity, ball, normal), |plan| plan.time);
    time + penalty.as_secs_f32()
}

/// Everybody who can take a pass, in the order of their ids.
fn receivers(ctx: &Ctx<'_>, zones: &zones::Zones) -> FixedVec<Receiver, MAX_ROBOTS> {
    let cfg = &ctx.cfg.know.attack;
    let field = ctx.field;
    let ball = ctx.ball_pos();
    let to_own_goal = (field.own_goal() - ball).normalize_or_zero();

    let mut receivers = FixedVec::new();
    for id in ctx.own().ids() {
        let Some(me) = ctx.me(id) else { continue };
        let target = match ctx.roles[id.index()] {
            Some(Role::Waiter { target, .. }) => target,
            Some(Role::Supporter { zone, defensive }) => {
                let Some(zone) = zones.all.get(zone as usize) else { continue };
                if defensive { zone.best_defence } else { zone.best_offence }
            }
            _ => continue,
        };
        // The referee can name another goalkeeper at any time, and roles are a tick old.
        if ctx.our_keeper() == Some(id) || !me.caps.flat_kick || me.caps.printed {
            continue;
        }
        // Only the goalkeeper may touch the ball in our penalty area, and nobody of ours in
        // theirs.
        let legal = field.playing_area(0.0).contains(target)
            && !field.own_penalty_area(field.robot_radius, 0.0).contains(target)
            && !field.opp_penalty_area(field.robot_radius, 0.0).contains(target);
        let reached = me.position.distance(target) <= cfg.receiver_reached_distance;
        let far_enough = target.distance(ball) >= cfg.min_pass_distance;
        let towards_own_goal = (target - ball).normalize_or_zero().dot(to_own_goal) >= cfg.max_own_goal_cos;
        if !legal || !reached || !far_enough || towards_own_goal {
            continue;
        }
        let open = open_angle::to_goal(ctx, target, Some(id)).width;
        // One place per robot: it is never full.
        let _ = receivers.push(Receiver { id, target, open });
    }
    receivers
}

/// The one that sees the most of the goal, the lowest id among equals. Not `passer` itself.
fn best_receiver(receivers: &[Receiver], passer: RobotId) -> Option<Receiver> {
    let mut best: Option<Receiver> = None;
    for receiver in receivers.iter().filter(|receiver| receiver.id != passer) {
        if best.is_none_or(|best| receiver.open > best.open) {
            best = Some(*receiver);
        }
    }
    best
}

fn pass_to(ctx: &Ctx<'_>, target: Vec2) -> Decision {
    let cfg = &ctx.cfg.know.attack;
    let kick = if lane_blocked(ctx, ctx.ball_pos(), target, cfg.pass_blocker_radius) {
        Kick::Chip { distance: cfg.pass_chip_distance }
    } else {
        Kick::Flat { speed: cfg.pass_speed }
    };
    Decision { target, kick, is_pass: true }
}

/// Where a ball shot at the middle of `gap` crosses the goal line, at least its radius
/// inside the posts.
fn aim(ctx: &Ctx<'_>, gap: OpenAngle) -> Vec2 {
    let goal = ctx.field.opp_goal();
    let ball = ctx.ball_pos();
    let direction = gap.center.to_vec();
    let to_line = goal.x - ball.x;
    // On the goal line, or aimed along it, there is no crossing.
    if to_line <= 0.0 || direction.x <= 1e-3 {
        return goal;
    }
    let y = ball.y + to_line * direction.y / direction.x;
    let reach = (ctx.field.goal_width / 2.0 - ctx.ball_radius()).max(0.0);
    Vec2::new(goal.x, y.clamp(-reach, reach))
}

/// An opponent stands closer than `radius` to the way from `from` to `to`. One behind the
/// start or past the end is not in the way, however close it is.
fn lane_blocked(ctx: &Ctx<'_>, from: Vec2, to: Vec2, radius: f32) -> bool {
    let lane = Segment::new(from, to);
    let Some(line) = lane.line() else { return true };
    let length = lane.length();
    ctx.opp().iter().any(|(_, robot)| {
        let along = line.project(robot.position);
        along > 0.0 && along < length && lane.distance(robot.position) < radius
    })
}

#[cfg(test)]
mod tests {
    use base::Vec3;
    use base::geom::Vec2Ext;
    use base::rng::Rng;
    use testkit::assert_close;

    use super::*;
    use crate::Config;
    use crate::know::zones::{Zone, Zones};
    use crate::testing::{Scene, id};

    const ATTACKER: Role = Role::Attacker { defending: false, allow_passing: true };

    fn one_zone(best_offence: Vec2) -> Zones {
        let mut zones = Zones::default();
        assert!(zones.all.push(Zone { best_offence, ..Default::default() }));
        zones
    }

    fn fresh(scene: &Scene, zones: &Zones) -> Attack {
        update(&mut Memory::default(), &scene.ctx(), zones)
    }

    fn waiter(x: f32, y: f32) -> Role {
        Role::Waiter { slot: 0, target: Vec2::new(x, y), look_at: None }
    }

    /// Robot 1 is behind the ball in the centre, an opponent covers the whole goal, and
    /// robot 2 waits for a pass on the wing.
    fn pass_scene() -> Scene {
        let mut scene = Scene::new();
        scene.us(1, -200.0, 0.0);
        scene.us(2, 2000.0, 1500.0);
        scene.them(1, 400.0, 0.0);
        scene.roles[1] = Some(ATTACKER);
        scene.roles[2] = Some(waiter(2000.0, 1500.0));
        scene
    }

    #[test]
    fn every_robot_on_the_field_has_a_cost_that_grows_with_distance() {
        let mut scene = Scene::new();
        for robot in 0..6 {
            scene.us(robot, -500.0 - 700.0 * robot as f32, 0.0);
        }
        let attack = fresh(&scene, &Zones::default());
        for robot in 0..5 {
            let near = attack.cost(id(robot)).expect("on the field");
            let far = attack.cost(id(robot + 1)).expect("on the field");
            assert!(near > 0.0 && near < far, "robot {robot}: {near} and then {far}");
        }
        assert!((6..MAX_ROBOTS).all(|robot| attack.cost(id(robot)).is_none()));
    }

    #[test]
    fn missing_hardware_costs() {
        let mut scene = Scene::new();
        scene.us(3, -1000.0, 300.0);
        let whole = fresh(&scene, &Zones::default()).cost(id(3)).expect("on the field");
        scene.cfg.robots[3].dribbler = false;
        let no_dribbler = fresh(&scene, &Zones::default()).cost(id(3)).expect("on the field");
        assert_close!(no_dribbler - whole, 0.1, 1e-4);
        scene.cfg.robots[3].chip_kick = false;
        let neither = fresh(&scene, &Zones::default()).cost(id(3)).expect("on the field");
        assert_close!(neither - whole, 5.1, 1e-4);
    }

    #[test]
    fn a_shot_goes_between_the_posts_and_only_from_close_by() {
        let mut scene = Scene::new();
        scene.us(1, -200.0, 0.0);
        scene.us(2, -900.0, 0.0);
        let attack = fresh(&scene, &Zones::default());
        for robot in [1, 2] {
            let shot = attack.decision(id(robot), false, true);
            assert!(!shot.is_pass);
            assert_eq!(shot.target.x, scene.world.field.half_length());
            assert!(shot.target.y.abs() < scene.world.field.goal_width / 2.0);
        }
        assert_eq!(attack.decision(id(1), false, true).kick, Kick::Flat { speed: 6000.0 });
        assert_eq!(attack.decision(id(2), false, true).kick, Kick::None);
    }

    #[test]
    fn a_shot_aims_at_the_middle_of_the_gap() {
        let mut scene = Scene::new();
        scene.ball(Vec2::new(4000.0, 300.0), Vec2::ZERO);
        let ctx = scene.ctx();
        let open = Vec2::new(ctx.field.half_length(), 500.0);
        let gap = OpenAngle { center: Angle::from_vec(open - ctx.ball_pos()), width: 0.1 };
        let target = aim(&ctx, gap);
        assert_close!(target.y, 500.0, 0.5);
        assert_eq!(target.x, open.x);

        // Even a smoothed middle that lags behind the ball stays between the posts.
        let seed = 5;
        let mut rng = Rng::new(seed);
        for _ in 0..500 {
            let x = rng.range(-6500.0, 6500.0);
            scene.ball(Vec2::new(x, rng.range(-4500.0, 4500.0)), Vec2::ZERO);
            let center = Angle::from_rad(rng.range(-3.2, 3.2));
            let target = aim(&scene.ctx(), OpenAngle { center, width: 0.1 });
            assert!(target.y.abs() < scene.world.field.goal_width / 2.0, "seed {seed}: {target}");
        }
    }

    /// The whole way from the scene to the target.
    #[test]
    #[ignore = "needs know::open_angle"]
    fn a_blocker_in_front_of_the_goal_centre_is_shot_past() {
        let mut scene = Scene::new();
        scene.ball(Vec2::new(4000.0, 0.0), Vec2::ZERO);
        scene.us(1, 3800.0, 0.0);
        scene.them(0, 5500.0, 0.0);
        scene.them(1, 5500.0, -170.0);
        scene.them(2, 5500.0, -340.0);
        scene.them(3, 5500.0, -510.0);
        let shot = fresh(&scene, &Zones::default()).decision(id(1), false, true);
        let ctx = scene.ctx();
        assert!(shot.target.y > 100.0 && shot.target.y < ctx.field.goal_width / 2.0, "{shot:?}");
        assert!(!lane_blocked(&ctx, ctx.ball_pos(), shot.target, 90.0), "{shot:?}");
    }

    #[test]
    fn a_covered_goal_means_a_pass_to_the_free_team_mate() {
        let mut scene = pass_scene();
        let decide = |scene: &Scene, zones: &Zones| fresh(scene, zones).decision(id(1), false, true);
        let pass = decide(&scene, &Zones::default());
        let expected =
            Decision { target: Vec2::new(2000.0, 1500.0), kick: Kick::Flat { speed: 4000.0 }, is_pass: true };
        assert_eq!(pass, expected);

        // Where a supporter is going counts, not where it is.
        scene.roles[2] = Some(Role::Supporter { zone: 0, defensive: false });
        let zones = one_zone(Vec2::new(2100.0, 1700.0));
        assert_eq!(decide(&scene, &zones).target, Vec2::new(2100.0, 1700.0));

        // The role decides whether a pass is allowed at all.
        assert!(!fresh(&scene, &zones).decision(id(1), false, false).is_pass);
        assert!(!fresh(&scene, &zones).decision(id(1), true, false).is_pass);

        // Nobody passes to itself.
        assert!(!fresh(&scene, &zones).decision(id(2), false, true).is_pass);

        // An opponent on the ball leaves no time for a pass.
        scene.them(2, 0.0, 120.0);
        assert!(!decide(&scene, &zones).is_pass);
    }

    #[test]
    fn a_pass_is_chipped_over_an_opponent_in_its_way() {
        let mut scene = pass_scene();
        scene.them(2, 1000.0, 750.0);
        let pass = fresh(&scene, &Zones::default()).decision(id(1), false, true);
        assert!(pass.is_pass && matches!(pass.kick, Kick::Chip { distance } if distance < 1000.0));

        // One right behind the ball, or right behind the receiver, is not in the way.
        scene.them(2, 2100.0, 1575.0);
        assert!(matches!(
            fresh(&scene, &Zones::default()).decision(id(1), false, true).kick,
            Kick::Flat { .. }
        ));
    }

    #[test]
    fn nobody_passes_to_where_the_ball_may_not_be_received() {
        let seed = 11;
        let mut rng = Rng::new(seed);
        let mut passes = 0;
        for case in 0..2000 {
            let mut scene = Scene::new();
            let field = scene.world.field;
            let mut anywhere = || Vec2::new(rng.range(-6400.0, 6400.0), rng.range(-4900.0, 4900.0));
            let ball = anywhere();
            scene.ball(ball, Vec2::ZERO);
            scene.us(1, ball.x - 200.0, ball.y);
            // Covers the goal, or everybody would shoot.
            let blocker = ball + (field.opp_goal() - ball).with_length(400.0);
            scene.them(0, blocker.x, blocker.y);
            scene.world.referee.goalkeepers[crate::testing::US.index()] = Some(id(0));
            for robot in [0, 2, 3, 4] {
                let target = anywhere();
                scene.us(robot, target.x, target.y);
                scene.roles[robot] = Some(waiter(target.x, target.y));
            }
            let keeper = scene.ctx().own().get(id(0)).expect("added above").position;
            let pass = fresh(&scene, &Zones::default()).decision(id(1), false, true);
            if !pass.is_pass {
                continue;
            }
            passes += 1;
            let at = pass.target;
            assert_ne!(at, keeper, "seed {seed} case {case}: a pass to the keeper");
            assert!(field.playing_area(0.0).contains(at), "seed {seed} case {case}: {at}");
            assert!(!field.own_penalty_area(0.0, 500.0).contains(at), "seed {seed} case {case}: {at}");
            assert!(!field.opp_penalty_area(0.0, 500.0).contains(at), "seed {seed} case {case}: {at}");
            assert!(at.distance(ball) >= 1000.0, "seed {seed} case {case}: {at}");
        }
        assert!(passes > 100, "only {passes} cases had a pass");
    }

    #[test]
    fn clearing_chips_over_a_blocker_and_shoots_without_one() {
        let mut scene = Scene::new();
        scene.ball(Vec2::new(-3000.0, 1000.0), Vec2::ZERO);
        scene.us(1, -3200.0, 1000.0);
        let clear = |scene: &Scene| fresh(scene, &Zones::default()).decision(id(1), true, false);
        assert_eq!(clear(&scene).kick, Kick::Flat { speed: 6000.0 });
        // Behind the ball, on the side of our goal.
        scene.them(1, -3080.0, 1010.0);
        assert_eq!(clear(&scene).kick, Kick::Flat { speed: 6000.0 });
        scene.them(1, -2500.0, 950.0);
        assert_eq!(clear(&scene).kick, Kick::Chip { distance: 1631.0 });
    }

    /// How long after the reason to pass went away the attacker still passes.
    fn held_for(dt: Duration, blip: Option<Duration>) -> Option<Duration> {
        let mut scene = pass_scene();
        let mut memory = Memory::default();
        let zones = Zones::default();
        let mut decide = |scene: &Scene| {
            update(&mut memory, &Ctx { dt, ..scene.ctx() }, &zones).decision(id(1), false, true).is_pass
        };
        for _ in 0..20 {
            assert!(decide(&scene));
            scene.world.time += dt;
        }
        let start = scene.world.time;
        while scene.world.time - start < Duration::from_secs(2) {
            let elapsed = scene.world.time - start;
            let pressed = blip.is_none_or(|blip| elapsed < blip);
            scene.them(2, if pressed { 0.0 } else { 3000.0 }, 120.0);
            if !decide(&scene) {
                return Some(elapsed);
            }
            scene.world.time += dt;
        }
        None
    }

    #[test]
    fn a_choice_is_held_for_a_time_and_not_for_a_number_of_ticks() {
        let hold = Config::default().know.attack.hold;
        for dt in [Duration::from_millis(5), Duration::from_millis(16)] {
            let held = held_for(dt, None).expect("changes its mind in the end");
            assert!(held >= hold && held < hold + dt, "{held:?} with ticks of {dt:?}");
            assert_eq!(held_for(dt, Some(hold / 2.0)), None, "a blip changed its mind");
        }
    }

    #[test]
    fn a_pass_without_a_receiver_is_dropped_at_once() {
        let mut scene = pass_scene();
        let mut memory = Memory::default();
        let zones = Zones::default();
        assert!(update(&mut memory, &scene.ctx(), &zones).decision(id(1), false, true).is_pass);
        scene.roles[2] = None;
        assert!(!update(&mut memory, &scene.ctx(), &zones).decision(id(1), false, true).is_pass);
    }

    #[test]
    fn the_answer_is_the_same_in_a_mirror() {
        let seed = 23;
        let mut rng = Rng::new(seed);
        for case in 0..300 {
            let mut scenes = [Scene::new(), Scene::new()];
            let mut anywhere = || Vec2::new(rng.range(-5500.0, 5500.0), rng.range(-4300.0, 4300.0));
            let ball = anywhere();
            let near = ball + Vec2::new(-150.0, 90.0);
            let ours: [Vec2; 4] = core::array::from_fn(|_| anywhere());
            let theirs: [Vec2; 5] = core::array::from_fn(|_| anywhere());
            for (scene, side) in scenes.iter_mut().zip([1.0, -1.0]) {
                scene.ball_3d(Vec3::new(ball.x, ball.y * side, 0.0), Vec3::ZERO);
                scene.us(1, near.x, near.y * side);
                for (robot, at) in ours.iter().enumerate() {
                    scene.us(robot + 2, at.x, at.y * side);
                    scene.roles[robot + 2] = Some(waiter(at.x, at.y * side));
                }
                for (robot, at) in theirs.iter().enumerate() {
                    scene.them(robot, at.x, at.y * side);
                }
            }
            let [here, there] = scenes.map(|scene| fresh(&scene, &Zones::default()));
            for (defending, passing) in [(false, true), (true, false)] {
                let a = here.decision(id(1), defending, passing);
                let b = there.decision(id(1), defending, passing);
                assert_eq!((a.kick, a.is_pass), (b.kick, b.is_pass), "seed {seed} case {case}");
                // Tenths of a millimetre are lost in the angle to the far goal.
                assert_close!(a.target.x, b.target.x, 1.0, "seed {seed} case {case}");
                assert_close!(a.target.y, -b.target.y, 1.0, "seed {seed} case {case}");
            }
            let (a, b) = (here.cost(id(1)), there.cost(id(1)));
            assert_close!(a.expect("there"), b.expect("there"), 1e-3, "seed {seed} case {case}");
        }
    }
}
