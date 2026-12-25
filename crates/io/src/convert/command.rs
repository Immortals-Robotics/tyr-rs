use base::msg::{Commands, Kick, RobotCommand};
use base::{Angle, RobotArray, RobotId};
use config::Config;
use proto::robot::{nrf, udp};
use proto::sim;

const MM_PER_M: f32 = 1000.0;

/// m/s².
const GRAVITY: f32 = base::ball::GRAVITY / MM_PER_M;

/// How commands become what each link sends.
///
/// The simulators and the newer robots take physical units. The older robots take device units
/// that nobody has written down, so everything under `nrf` is a calibration. Its defaults send
/// what TyrSharp sent; they are not measurements.
#[derive(Config, Clone, Copy, PartialEq, Debug)]
pub struct LinkCfg {
    /// Limit for the speed of a robot, on every link
    #[config(default = 6000.0, unit = "mm/s", range = 0.0..=10000.0, step = 100.0)]
    pub max_speed: f32,
    /// Limit for the turning rate, where the link takes one: in simulation. A real robot is sent
    /// the heading and turns by its own controller
    #[config(default = 20.0, unit = "rad/s", range = 0.0..=100.0, step = 1.0)]
    pub max_angular_speed: f32,
    /// Limit for the surface speed of the dribbler, in both directions, on every link. The
    /// default is the end of the slider in TyrSharp's bench tool
    #[config(default = 10000.0, unit = "mm/s", range = 0.0..=10000.0, step = 100.0)]
    pub max_dribbler_speed: f32,
    /// Limit for the force of the dribbler, on every link. The default is the end of the slider
    /// in TyrSharp's bench tool
    #[config(default = 20.0, unit = "N", range = 0.0..=20.0, step = 0.5)]
    pub max_dribbler_force: f32,
    /// Limit for the speed at which the ball leaves a robot, flat or chipped, on every link.
    /// The rules allow 6500
    #[config(default = 6500.0, unit = "mm/s", range = 0.0..=10000.0, step = 100.0)]
    pub max_kick_speed: f32,
    /// Elevation at which a chipped ball leaves the robot. In simulation we choose it, and 45°
    /// carries furthest for its speed and is least sensitive to an error in the angle. The newer
    /// robots are asked for a launch speed, so for them it has to be the angle of their chipper.
    /// For the older ones it only scales the chipper gain
    #[config(default = Angle::from_deg(45.0), range = 10.0..=80.0, step = 1.0)]
    pub chip_angle: Angle,
    pub sim: SimCfg,
    pub nrf: NrfCfg,
    pub udp: UdpCfg,
}

/// The simulators, all of which take the league's simulation protocol.
#[derive(Config, Clone, Copy, PartialEq, Debug)]
pub struct SimCfg {
    /// Turning rate per radian of heading error, since simulators take a rate and no heading.
    /// The default is TyrSharp's: the error in degrees, divided by 10
    #[config(default = 18.0 / core::f32::consts::PI, unit = "1/s", range = 0.0..=50.0, step = 0.1)]
    pub turn_gain: f32,
    /// Radius of the dribbler bar, which turns its surface speed into rpm. An assumption, not
    /// measured on a robot
    #[config(default = 7.0, unit = "mm", range = 1.0..=50.0, step = 0.5)]
    pub dribbler_radius: f32,
}

/// The older robots, reached by radio.
#[derive(Config, Clone, Copy, PartialEq, Debug)]
pub struct NrfCfg {
    /// Speed that one unit on the wire stands for. From TyrSharp, unverified
    #[config(default = 22.0, unit = "mm/s", range = 1.0..=1000.0)]
    pub velocity_unit: f32,
    /// Power is a whole number from 0 to 100
    #[config(default = nrf_kickers())]
    pub kickers: KickerCfg,
}

/// The newer robots, each reached by UDP datagrams of its own (`docs/robot-link.md`).
#[derive(Config, Clone, Copy, PartialEq, Debug)]
pub struct UdpCfg {
    /// Corrects the launch speed a robot is asked for, in m/s, for a kicker that kicks harder or
    /// softer than it is told. The default asks for the speed itself
    pub kickers: KickerCfg,
    /// Force on the dribbler from which a ball at the light barrier counts as held
    #[config(default = 1.0, unit = "N", range = 0.0..=20.0, step = 0.1)]
    pub contact_force: f32,
}

/// What a link is sent for a kick of some speed: `gain * speed + offset`, limited to what the link
/// takes. That is a power for the older robots, and a corrected speed for the newer ones.
///
/// The speed is that of the ball as it leaves the robot, in m/s. For a chip it follows from
/// the distance `d` and [`LinkCfg::chip_angle`] `a`: `sqrt(g d / sin 2a)`. A line fits this
/// better than the distance, which grows with the square of the speed.
#[derive(Config, Clone, Copy, PartialEq, Debug)]
pub struct KickCurve {
    /// Per m/s of the kick: power for the older robots, m/s for the newer ones
    #[config(default = 1.0)]
    pub gain: f32,
    /// At no speed, in the same unit
    #[config(default = 0.0)]
    pub offset: f32,
}

/// The calibration of both kickers of every robot on one link.
#[derive(Config, Clone, Copy, PartialEq, Debug)]
pub struct KickerCfg {
    pub flat: KickCurve,
    pub chip: KickCurve,
    /// The robots whose flat kicker has been measured. The others use `flat`
    #[config(default = RobotArray::new())]
    pub flat_by_robot: RobotArray<KickCurve>,
    /// The robots whose chipper has been measured. The others use `chip`
    #[config(default = RobotArray::new())]
    pub chip_by_robot: RobotArray<KickCurve>,
}

/// TyrSharp's `ShootCalibration`. Its chip power has no unit. C++ Tyr's simulator is the one
/// place that gives it a meaning, 20 per m/s of launch speed at 45°, so that is the unit here.
fn nrf_kickers() -> KickerCfg {
    const CHIP_POWER_PER_SPEED: f32 = 20.0;
    const FLAT: [(f32, f32); 8] = [
        (4.45, 2.59),
        (4.48, 2.6),
        (3.42, 3.43),
        (6.22, -0.43),
        (9.74, 12.8),
        (4.46, 2.66),
        (9.74, 12.8),
        (4.02, 3.38),
    ];
    const CHIP: [(f32, f32); 8] = [
        (1.0, 2.32507),
        (0.77461, 2.81861),
        (1.69062, 1.54292),
        (0.90561, 3.13007),
        (1.01367, 1.74667),
        (1.01367, 1.74667),
        (1.45657, 1.18770),
        (1.01367, 1.74667),
    ];
    let by_robot = |curves: [(f32, f32); 8], scale: f32| {
        let mut out = RobotArray::new();
        for (id, (gain, offset)) in RobotId::all().zip(curves) {
            out.insert(id, KickCurve { gain: gain * scale, offset });
        }
        out
    };
    KickerCfg {
        flat: KickCurve { gain: 1.0, offset: 0.0 },
        chip: KickCurve { gain: CHIP_POWER_PER_SPEED, offset: 0.0 },
        flat_by_robot: by_robot(FLAT, 1.0),
        chip_by_robot: by_robot(CHIP, CHIP_POWER_PER_SPEED),
    }
}

/// The command to act on, within the limits for motion and dribbler, or `None` when the robot
/// has to halt.
fn active(commands: &Commands, id: RobotId, cfg: &LinkCfg) -> Option<RobotCommand> {
    let mut command = *commands.robots.get(id).filter(|command| !command.halt)?;
    let kick = match command.kick {
        Kick::None => 0.0,
        Kick::Flat { speed } => speed,
        Kick::Chip { distance } => distance,
    };
    let dribbler = command.dribbler.unwrap_or_default();
    let numbers = [command.velocity.x, command.velocity.y, kick, dribbler.speed, dribbler.force];
    if !numbers.iter().all(|v| v.is_finite()) {
        return None;
    }
    // In `f64`, where the square of no `f32` overflows.
    let max_speed = f64::from(cfg.max_speed.max(0.0));
    command.velocity = command.velocity.as_dvec2().clamp_length_max(max_speed).as_vec2();
    if let Some(dribbler) = &mut command.dribbler {
        dribbler.speed = clamp_abs(dribbler.speed, cfg.max_dribbler_speed);
        dribbler.force = dribbler.force.clamp(0.0, cfg.max_dribbler_force.max(0.0));
    }
    Some(command)
}

/// Limits the size of `value` and keeps its sign.
fn clamp_abs(value: f32, max: f32) -> f32 {
    let max = max.max(0.0);
    value.clamp(-max, max)
}

/// The speed at which the ball should leave the robot, in m/s, as (flat, chip). At least one
/// of them is 0.
fn launch_speeds(kick: Kick, cfg: &LinkCfg) -> (f32, f32) {
    let max = cfg.max_kick_speed.max(0.0) / MM_PER_M;
    match kick {
        Kick::None => (0.0, 0.0),
        Kick::Flat { speed } => ((speed / MM_PER_M).clamp(0.0, max), 0.0),
        Kick::Chip { distance } => {
            let sin_2a = (cfg.chip_angle + cfg.chip_angle).sin();
            // Along the ground or straight up no speed gives a distance. The sine of half a turn
            // is not quite 0, hence the margin; the range of `chip_angle` stays above 0.34.
            let possible = distance > 0.0 && sin_2a > 0.01;
            (0.0, if possible { (GRAVITY * distance / MM_PER_M / sin_2a).sqrt().min(max) } else { 0.0 })
        }
    }
}

impl KickerCfg {
    /// The power for each kicker, from 0 to `max`, as (flat, chip). At least one is 0.
    fn powers(&self, id: RobotId, (flat, chip): (f32, f32), max: f32) -> (f32, f32) {
        let power = |speed: f32, curve: &KickCurve| {
            // The offset alone must not fire a kicker.
            if speed > 0.0 { (curve.gain * speed + curve.offset).clamp(0.0, max) } else { 0.0 }
        };
        (
            power(flat, self.flat_by_robot.get(id).unwrap_or(&self.flat)),
            power(chip, self.chip_by_robot.get(id).unwrap_or(&self.chip)),
        )
    }
}

/// A command as the simulators want it. The default is a halt: brake, kicker and
/// dribbler off.
#[derive(Default)]
struct SimCommand {
    /// m/s, in the robot's own frame.
    forward: f32,
    left: f32,
    /// rad/s.
    turn: f32,
    /// m/s, along `kick_angle` above the ground.
    kick_speed: f32,
    kick_angle: Angle,
    dribbler_rpm: f32,
}

fn sim_command(commands: &Commands, id: RobotId, cfg: &LinkCfg) -> SimCommand {
    let Some(command) = active(commands, id, cfg) else { return SimCommand::default() };
    let facing = command.angle.to_vec();
    let velocity = command.velocity / MM_PER_M;
    let (flat, chip) = launch_speeds(command.kick, cfg);
    let bar = core::f32::consts::TAU * cfg.sim.dribbler_radius;
    let turn = (command.target_angle - command.angle).rad() * cfg.sim.turn_gain;
    let sim = SimCommand {
        forward: velocity.dot(facing),
        left: velocity.dot(facing.perp()),
        turn: clamp_abs(turn, cfg.max_angular_speed),
        kick_speed: flat + chip,
        kick_angle: if chip > 0.0 { cfg.chip_angle } else { Angle::ZERO },
        dribbler_rpm: command.dribbler.map_or(0.0, |dribbler| dribbler.speed / bar * 60.0),
    };
    // The encoders of the robots' links check this themselves; prost sends what it is given.
    let numbers = [sim.forward, sim.left, sim.turn, sim.kick_speed, sim.dribbler_rpm];
    if numbers.iter().all(|v| v.is_finite()) { sim } else { SimCommand::default() }
}

/// Fills `out` with the commands for a simulator with the league's simulation protocol. The
/// packet does not name the team: each has its own port.
///
/// Bit `i` of `robots` says whether to address robot `i`, as in [`RobotArray::mask`]. A robot
/// that is addressed and not in `commands` gets a halt. Pass the robots that are on the field:
/// a simulator answers every command for one that is not with an error.
pub fn sim_control(commands: &Commands, robots: u16, cfg: &LinkCfg, out: &mut sim::RobotControl) {
    out.robot_commands.clear();
    let addressed = RobotId::all().filter(|id| robots & (1 << id.index()) != 0);
    out.robot_commands.extend(addressed.map(|id| {
        let command = sim_command(commands, id, cfg);
        let velocity =
            sim::MoveLocalVelocity { forward: command.forward, left: command.left, angular: command.turn };
        sim::RobotCommand {
            id: id.get().into(),
            move_command: Some(sim::RobotMoveCommand {
                command: Some(sim::MoveCommand::LocalVelocity(velocity)),
            }),
            kick_speed: Some(command.kick_speed),
            kick_angle: Some(command.kick_angle.deg()),
            dribbler_speed: Some(command.dribbler_rpm),
        }
    }));
}

/// Writes the datagram for the radio base station, a frame for each of the 16 robots and the
/// heartbeat, and returns its length. The protocol has no field for the dribbler.
pub fn nrf_datagram(commands: &Commands, cfg: &LinkCfg, out: &mut [u8; nrf::MAX_DATAGRAM]) -> usize {
    let mut len = 0;
    for id in RobotId::all() {
        let frame = match active(commands, id, cfg) {
            None => nrf::Frame::Halt { robot: id.get() },
            Some(command) => {
                let velocity = command.velocity / cfg.nrf.velocity_unit;
                let speeds = launch_speeds(command.kick, cfg);
                let (flat, chip) = cfg.nrf.kickers.powers(id, speeds, 100.0);
                nrf::Frame::Move(nrf::Move {
                    robot: id.get(),
                    vx: velocity.x,
                    vy: velocity.y,
                    target_angle: command.target_angle.deg(),
                    current_angle: command.angle.deg(),
                    // Drops the fraction, as the senders this was calibrated with do.
                    kick: flat as u8,
                    chip: chip as u8,
                })
            }
        };
        len += frame.encode(&mut out[len..]);
    }
    len + nrf::Frame::Heartbeat.encode(&mut out[len..])
}

/// The command for one of the newer robots, without what the link adds: `session`, `seq` and
/// `kick_id` are 0. A `kick_speed` above 0 says that a kick is wanted.
///
/// The capacitors charge while the robot plays and discharge when its halt says so
/// ([`RobotCommand::discharge`]). Any other halt, and a robot without a command, leaves them
/// as they are, so a robot on the field can kick as soon as it plays on and one on a table is
/// not charged. The robot itself ends that after a second and discharges. When a halt discharges
/// is the shell's rule, not this function's.
pub fn robot_command(commands: &Commands, id: RobotId, cfg: &LinkCfg) -> udp::Command {
    let robot = id.get();
    let Some(command) = active(commands, id, cfg) else {
        let discharge = commands.robots.get(id).is_some_and(|command| command.halt && command.discharge);
        return udp::Command { robot, halt: true, discharge, ..Default::default() };
    };
    let velocity = command.velocity / MM_PER_M;
    let max_kick = cfg.max_kick_speed.max(0.0) / MM_PER_M;
    let (flat, chip) = cfg.udp.kickers.powers(id, launch_speeds(command.kick, cfg), max_kick);
    let dribbler = command.dribbler.unwrap_or_default();
    udp::Command {
        robot,
        charge: true,
        chip: chip > 0.0,
        kick_speed: flat + chip,
        vx: velocity.x,
        vy: velocity.y,
        current_angle: command.angle.rad(),
        target_angle: command.target_angle.rad(),
        dribbler_speed: dribbler.speed / MM_PER_M,
        dribbler_force: dribbler.force,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use base::msg::Dribbler;
    use base::{TeamColor, Vec2};
    use testkit::assert_close;

    use super::*;

    const ID: RobotId = RobotId::from_index(3);

    fn one(command: RobotCommand) -> Commands {
        let mut commands = Commands { team: TeamColor::Blue, ..Default::default() };
        commands.robots.insert(ID, command);
        commands
    }

    fn driving() -> RobotCommand {
        RobotCommand {
            halt: false,
            discharge: false,
            velocity: Vec2::new(2200.0, -550.0),
            angle: Angle::from_deg(-45.0),
            target_angle: Angle::from_deg(90.0),
            kick: Kick::None,
            dribbler: None,
        }
    }

    fn kicking(kick: Kick) -> Commands {
        one(RobotCommand { kick, ..driving() })
    }

    /// A chip that TyrSharp's `power` stands for: `power / 20` m/s at 45°.
    fn chip_of_power(power: f32) -> Kick {
        Kick::Chip { distance: (power / 20.0).powi(2) / GRAVITY * MM_PER_M }
    }

    fn sim_wire(commands: &Commands) -> Vec<sim::RobotCommand> {
        let mut out = sim::RobotControl::default();
        // Filled before, as the caller reuses it.
        sim_control(&one(driving()), u16::MAX, &LinkCfg::default(), &mut out);
        sim_control(commands, u16::MAX, &LinkCfg::default(), &mut out);
        assert!(out.robot_commands.iter().map(|c| c.id).eq(0..16));
        out.robot_commands
    }

    fn local(command: &sim::RobotCommand) -> sim::MoveLocalVelocity {
        match command.move_command.as_ref().unwrap().command.unwrap() {
            sim::MoveCommand::LocalVelocity(velocity) => velocity,
            other => panic!("{other:?}"),
        }
    }

    /// The frames of a datagram, without the heartbeat.
    fn nrf_wire(commands: &Commands) -> Vec<nrf::Frame> {
        let mut out = [0xaa; nrf::MAX_DATAGRAM];
        let len = nrf_datagram(commands, &LinkCfg::default(), &mut out);
        let (mut rest, mut frames) = (&out[..len], Vec::new());
        while !rest.is_empty() {
            let frame = nrf::Frame::decode(rest).unwrap();
            rest = &rest[frame.wire_len()..];
            frames.push(frame);
        }
        assert_eq!(frames.pop(), Some(nrf::Frame::Heartbeat));
        assert_eq!(frames.len(), 16);
        frames
    }

    fn nrf_move(commands: &Commands) -> nrf::Move {
        match nrf_wire(commands)[ID.index()] {
            nrf::Frame::Move(m) => m,
            other => panic!("{other:?}"),
        }
    }

    /// What the robot `ID` reads from the datagram it is sent.
    fn udp_wire(commands: &Commands, cfg: &LinkCfg) -> udp::Command {
        let mut out = [0xaa; udp::Command::LEN];
        robot_command(commands, ID, cfg).encode(&mut out);
        udp::Command::decode(&out).unwrap()
    }

    fn udp_command(commands: &Commands) -> udp::Command {
        udp_wire(commands, &LinkCfg::default())
    }

    /// A halt that leaves the capacitors alone.
    const UDP_HALT: udp::Command = udp::Command {
        robot: 3,
        session: 0,
        seq: 0,
        halt: true,
        charge: false,
        discharge: false,
        kick_id: 0,
        chip: false,
        kick_speed: 0.0,
        vx: 0.0,
        vy: 0.0,
        current_angle: 0.0,
        target_angle: 0.0,
        dribbler_speed: 0.0,
        dribbler_force: 0.0,
    };

    /// `true` when every link tells the robot `ID` to halt.
    fn halted_everywhere(commands: &Commands) -> bool {
        let sim = sim_wire(commands)[ID.index()];
        let zero = sim::MoveLocalVelocity { forward: 0.0, left: 0.0, angular: 0.0 };
        let sim_halt = local(&sim) == zero && sim.kick_speed == Some(0.0) && sim.dribbler_speed == Some(0.0);
        let nrf_halt = nrf_wire(commands)[ID.index()] == nrf::Frame::Halt { robot: 3 };
        let udp_halt = udp_command(commands) == UDP_HALT;
        assert!(sim_halt == nrf_halt && sim_halt == udp_halt, "{commands:?}");
        sim_halt
    }

    #[test]
    fn everything_that_is_not_a_good_command_is_a_halt() {
        assert!(!halted_everywhere(&one(driving())));
        assert!(halted_everywhere(&Commands::default()));
        assert!(halted_everywhere(&one(RobotCommand::HALT)));
        assert!(halted_everywhere(&one(RobotCommand { halt: true, ..driving() })));
        // Without `halt` the flag means nothing.
        assert!(!halted_everywhere(&one(RobotCommand { discharge: true, ..driving() })));
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            for command in [
                RobotCommand { velocity: Vec2::new(bad, 0.0), ..driving() },
                RobotCommand { velocity: Vec2::new(0.0, bad), ..driving() },
                RobotCommand { kick: Kick::Flat { speed: bad }, ..driving() },
                RobotCommand { kick: Kick::Chip { distance: bad }, ..driving() },
                RobotCommand { dribbler: Some(Dribbler { speed: bad, force: 1.0 }), ..driving() },
                RobotCommand { dribbler: Some(Dribbler { speed: 1.0, force: bad }), ..driving() },
            ] {
                assert!(halted_everywhere(&one(command)), "{command:?}");
            }
        }
    }

    #[test]
    fn huge_commands_are_limited_on_every_link() {
        // 6000 mm/s at 45° is 4242.64 along each axis: 192.847 in the radio's unit of 22 mm/s.
        // Half precision has steps of 0.125 there.
        for huge in [5000.0, 1e7, 3e38] {
            let commands = one(RobotCommand {
                velocity: Vec2::new(huge, huge),
                angle: Angle::ZERO,
                dribbler: Some(Dribbler { speed: huge.max(2e4), force: huge }),
                ..driving()
            });
            let sim = sim_wire(&commands)[3];
            assert_close!(local(&sim).forward, 4.242_641, 1e-5);
            assert_close!(local(&sim).left, 4.242_641, 1e-5);
            // 10 m/s over a circumference of 43.9823 mm.
            assert_close!(sim.dribbler_speed.unwrap(), 13_641.85, 0.05);
            let nrf = nrf_move(&commands);
            assert_close!(nrf.vx, 192.847, 0.07);
            assert_close!(nrf.vy, 192.847, 0.07);
            let udp = udp_command(&commands);
            assert!(!udp.halt);
            assert_close!(udp.vx, 4.242_641, 1e-5);
            assert_close!(udp.vy, 4.242_641, 1e-5);
            assert_eq!((udp.dribbler_speed, udp.dribbler_force), (10.0, 20.0));
        }
        // Along one axis, backwards, with the dribbler pushing.
        let dribbler = Some(Dribbler { speed: -3e38, force: -3e38 });
        let commands = one(RobotCommand { velocity: Vec2::new(-1e7, 0.0), dribbler, ..driving() });
        let udp = udp_command(&commands);
        assert_close!(udp.vx, -6.0, 1e-5);
        assert_eq!((udp.vy, udp.dribbler_speed, udp.dribbler_force), (0.0, -10.0, 0.0));
    }

    #[test]
    fn the_limits_can_be_lowered() {
        let cfg = LinkCfg {
            max_speed: 1500.0,
            max_angular_speed: 2.0,
            max_dribbler_speed: 500.0,
            max_dribbler_force: 1.0,
            ..Default::default()
        };
        let command = RobotCommand {
            velocity: Vec2::new(3000.0, -4000.0),
            angle: Angle::ZERO,
            target_angle: Angle::from_deg(-90.0),
            dribbler: Some(Dribbler { speed: 2000.0, force: 5.0 }),
            ..driving()
        };
        let mut sim = sim::RobotControl::default();
        sim_control(&one(command), u16::MAX, &cfg, &mut sim);
        // 3-4-5: 1500 mm/s is 900 and -1200. The turn would be 5.73 * -1.57 = -9 rad/s.
        let velocity = local(&sim.robot_commands[3]);
        assert_close!(velocity.forward, 0.9, 1e-6);
        assert_close!(velocity.left, -1.2, 1e-6);
        assert_eq!(velocity.angular, -2.0);
        let udp = udp_wire(&one(command), &cfg);
        assert_close!(udp.vx, 0.9, 1e-6);
        assert_close!(udp.vy, -1.2, 1e-6);
        assert_eq!((udp.dribbler_speed, udp.dribbler_force), (0.5, 1.0));
        // Below the limit nothing changes, to the bit.
        let slow = RobotCommand { velocity: Vec2::new(123.456, -7.89), ..command };
        assert_eq!(active(&one(slow), ID, &cfg).unwrap().velocity, slow.velocity);
    }

    /// Only a calibration built in code can do this: the config file has ranges.
    #[test]
    fn a_number_that_overflows_on_the_way_out_is_a_halt() {
        let mut cfg = LinkCfg::default();
        cfg.sim.dribbler_radius = 0.0;
        cfg.nrf.velocity_unit = 0.0;
        // A gain that is infinite stops at the limit; only this one gets through.
        cfg.udp.kickers.flat.gain = f32::NAN;
        let dribbler = Some(Dribbler { speed: 1000.0, force: 1.0 });
        let kick = Kick::Flat { speed: 3000.0 };
        let commands = one(RobotCommand { dribbler, kick, ..driving() });

        let mut sim = sim::RobotControl::default();
        sim_control(&commands, 1 << 3, &cfg, &mut sim);
        let halt = sim::MoveLocalVelocity { forward: 0.0, left: 0.0, angular: 0.0 };
        assert_eq!((local(&sim.robot_commands[0]), sim.robot_commands[0].dribbler_speed), (halt, Some(0.0)));

        let mut datagram = [0; nrf::MAX_DATAGRAM];
        let len = nrf_datagram(&commands, &cfg, &mut datagram);
        let mut halts = [0; nrf::MAX_DATAGRAM];
        let halts_len = nrf_datagram(&Commands::default(), &cfg, &mut halts);
        assert_eq!(datagram[..len], halts[..halts_len]);

        // Like every halt that is not for people on the field, it leaves the capacitors as they are.
        assert_eq!(udp_wire(&commands, &cfg), UDP_HALT);
    }

    #[test]
    fn a_simulator_gets_commands_for_the_robots_it_has() {
        let mut out = sim::RobotControl::default();
        // Robots 0, 3 and 15, of which only 3 has a command.
        sim_control(&one(driving()), 0b1000_0000_0000_1001, &LinkCfg::default(), &mut out);
        assert!(out.robot_commands.iter().map(|c| c.id).eq([0, 3, 15]));
        let moves = out.robot_commands.iter().map(|c| local(c).forward != 0.0);
        assert!(moves.eq([false, true, false]));
        sim_control(&one(driving()), 0, &LinkCfg::default(), &mut out);
        assert!(out.robot_commands.is_empty());
    }

    #[test]
    fn velocity_in_the_robot_frame() {
        // Facing +y, so field +x is to the right.
        let command = RobotCommand {
            velocity: Vec2::new(1000.0, 2000.0),
            angle: Angle::from_deg(90.0),
            target_angle: Angle::from_deg(80.0),
            ..driving()
        };
        let sim = local(&sim_wire(&one(command))[3]);
        assert_close!(sim.forward, 2.0, 1e-6);
        assert_close!(sim.left, -1.0, 1e-6);
        // Ten degrees clockwise.
        assert_close!(sim.angular, -1.0, 1e-5);

        // The short way round.
        let command = RobotCommand {
            angle: Angle::from_deg(175.0),
            target_angle: Angle::from_deg(-175.0),
            ..driving()
        };
        assert_close!(local(&sim_wire(&one(command))[3]).angular, 1.0, 1e-4);
    }

    #[test]
    fn mirroring_does_not_change_what_a_simulated_robot_does() {
        testkit::for_seeds(200, |seed| {
            let mut rng = base::rng::Rng::new(seed);
            let commands = one(RobotCommand {
                velocity: Vec2::new(rng.range(-4000.0, 4000.0), rng.range(-4000.0, 4000.0)),
                angle: Angle::from_rad(rng.range(-3.0, 3.0)),
                target_angle: Angle::from_rad(rng.range(-3.0, 3.0)),
                kick: Kick::Flat { speed: 4000.0 },
                ..driving()
            });
            let mut mirrored = commands;
            mirrored.mirror();
            let (a, b) = (sim_wire(&commands)[3], sim_wire(&mirrored)[3]);
            assert_eq!(a.kick_speed, b.kick_speed);
            let (a, b) = (local(&a), local(&b));
            assert_close!(a.forward, b.forward, 1e-5);
            assert_close!(a.left, b.left, 1e-5);
            // A difference near half a turn can go either way.
            if a.angular.abs() < 17.9 {
                assert_close!(a.angular, b.angular, 1e-4);
            }
            // The speed is kept.
            let speed = commands.robots.get(ID).unwrap().velocity.length();
            assert_close!(a.forward.hypot(a.left) * 1000.0, speed, 0.01);
        });
    }

    #[test]
    fn simulated_kicks() {
        let kick = |kick| {
            let command = sim_wire(&kicking(kick))[3];
            (command.kick_speed.unwrap(), command.kick_angle.unwrap())
        };
        assert_eq!(kick(Kick::None), (0.0, 0.0));
        // TyrSharp asks for 3000 m/s here.
        assert_eq!(kick(Kick::Flat { speed: 3000.0 }), (3.0, 0.0));
        assert_eq!(kick(Kick::Flat { speed: 9000.0 }), (6.5, 0.0));
        assert_eq!(kick(Kick::Flat { speed: -100.0 }), (0.0, 0.0));
        assert_eq!(kick(Kick::Chip { distance: -100.0 }), (0.0, 0.0));
        // sqrt(9.81 * 2)
        let (speed, angle) = kick(Kick::Chip { distance: 2000.0 });
        assert_close!(speed, 4.429_447, 1e-5);
        assert_close!(angle, 45.0, 1e-4);
        assert_eq!(kick(Kick::Chip { distance: 10_000.0 }).0, 6.5);
    }

    /// The config file cannot hold these values, but code can.
    #[test]
    fn a_kick_that_makes_no_sense_is_no_kick() {
        let speeds = |degrees, max_kick_speed, kick| {
            let chip_angle = Angle::from_deg(degrees);
            launch_speeds(kick, &LinkCfg { chip_angle, max_kick_speed, ..Default::default() })
        };
        for degrees in [0.0, 90.0, 100.0, 180.0, -45.0] {
            for distance in [0.0, 2000.0, 1e30] {
                assert_eq!(speeds(degrees, 6500.0, Kick::Chip { distance }), (0.0, 0.0), "{degrees}");
            }
        }
        assert_eq!(speeds(45.0, 6500.0, Kick::Chip { distance: 0.0 }), (0.0, 0.0));
        for max in [-1.0, f32::NAN] {
            assert_eq!(speeds(45.0, max, Kick::Flat { speed: 3000.0 }), (0.0, 0.0));
            assert_eq!(speeds(45.0, max, Kick::Chip { distance: 2000.0 }), (0.0, 0.0));
        }
    }

    /// Flies the ball in small steps at several angles.
    #[test]
    fn a_chip_lands_where_it_was_asked_to() {
        for (degrees, distance) in [(45.0, 2000.0), (45.0, 4000.0), (30.0, 1500.0), (60.0, 2500.0)] {
            let cfg = LinkCfg { chip_angle: Angle::from_deg(degrees), ..Default::default() };
            let (_, speed) = launch_speeds(Kick::Chip { distance }, &cfg);
            let velocity = cfg.chip_angle.to_vec().as_dvec2() * f64::from(speed);
            let (mut x, mut z, mut vz, dt) = (0.0, 0.0, velocity.y, 1e-5);
            while z >= 0.0 {
                x += velocity.x * dt;
                z += vz * dt - 0.5 * f64::from(GRAVITY) * dt * dt;
                vz -= f64::from(GRAVITY) * dt;
            }
            assert_close!(x * 1000.0, f64::from(distance), 0.5, "{degrees} degrees");
        }
    }

    #[test]
    fn simulated_dribbler() {
        let dribbler = Some(Dribbler { speed: 2000.0, force: 2.0 });
        let commands = one(RobotCommand { dribbler, ..driving() });
        // 2000 mm/s over a circumference of 43.98 mm. TyrSharp asks for 2 rpm.
        assert_close!(sim_wire(&commands)[3].dribbler_speed.unwrap(), 2728.37, 0.05);
    }

    /// Worked out by hand from `Sender/Nrf.cs`.
    #[test]
    fn radio_frames_match_tyrsharp() {
        let m = nrf_move(&one(driving()));
        assert_eq!((m.robot, m.vx, m.vy), (3, 100.0, -25.0));
        assert_eq!((m.target_angle, m.current_angle, m.kick, m.chip), (90.0, -45.0, 0, 0));
        // Everybody else halts.
        let frames = nrf_wire(&one(driving()));
        assert_eq!(frames.iter().filter(|f| matches!(f, nrf::Frame::Halt { .. })).count(), 15);

        let power = |id: usize, kick| {
            let mut commands = Commands::default();
            commands.robots.insert(RobotId::from_index(id), RobotCommand { kick, ..driving() });
            match nrf_wire(&commands)[id] {
                nrf::Frame::Move(m) => (m.kick, m.chip),
                other => panic!("{other:?}"),
            }
        };
        let flat = |speed| Kick::Flat { speed };
        assert_eq!(power(0, flat(6500.0)), (31, 0)); // 4.45 * 6.5 + 2.59 = 31.5
        assert_eq!(power(0, flat(9000.0)), (31, 0)); // limited to 6500
        assert_eq!(power(3, flat(3000.0)), (18, 0)); // 6.22 * 3 - 0.43 = 18.2
        assert_eq!(power(4, flat(6500.0)), (76, 0)); // 9.74 * 6.5 + 12.8 = 76.1
        assert_eq!(power(9, flat(6500.0)), (6, 0)); // never calibrated
        assert_eq!(power(4, flat(0.0)), (0, 0));
        assert_eq!(power(3, flat(10.0)), (0, 0)); // 6.22 * 0.01 - 0.43 is below 0
        assert_eq!(power(0, chip_of_power(35.0)), (0, 37)); // 35 + 2.33
        assert_eq!(power(2, chip_of_power(50.0)), (0, 86)); // 1.69 * 50 + 1.54 = 86.1
        assert_eq!(power(1, chip_of_power(80.0)), (0, 64)); // 0.775 * 80 + 2.82 = 64.8
        for id in 0..16 {
            assert_eq!(power(id, chip_of_power(150.0)), (0, 100), "robot {id}");
        }
    }

    #[test]
    fn only_a_halt_that_says_so_discharges() {
        let discharge = udp::Command { discharge: true, ..UDP_HALT };
        assert_eq!(udp_command(&one(RobotCommand::HALT_DISCHARGE)), discharge);
        let halted = RobotCommand { halt: true, discharge: true, ..driving() };
        assert_eq!(udp_command(&one(halted)), discharge);
        // A robot that vision lost has no command, and one with a broken command halts: both
        // keep their charge.
        assert_eq!(udp_command(&Commands::default()), UDP_HALT);
        assert_eq!(udp_command(&one(RobotCommand::HALT)), UDP_HALT);
        let broken = RobotCommand { velocity: Vec2::new(f32::NAN, 0.0), discharge: true, ..driving() };
        assert_eq!(udp_command(&one(broken)), UDP_HALT);
        // A robot that plays charges, whatever the flag says.
        for flag in [false, true] {
            let playing = udp_command(&one(RobotCommand { discharge: flag, ..driving() }));
            assert_eq!((playing.halt, playing.charge, playing.discharge), (false, true, false));
        }
    }

    /// The units of `docs/robot-link.md`: SI, and no gain on the velocity.
    #[test]
    fn network_robots_are_sent_si_units() {
        let robot = udp_command(&one(driving()));
        assert_eq!((robot.robot, robot.session, robot.seq, robot.kick_id), (3, 0, 0, 0));
        assert_close!(robot.vx, 2.2, 1e-6);
        assert_close!(robot.vy, -0.55, 1e-6);
        assert_close!(robot.current_angle, -core::f32::consts::FRAC_PI_4, 1e-6);
        assert_close!(robot.target_angle, core::f32::consts::FRAC_PI_2, 1e-6);
        assert_eq!((robot.chip, robot.kick_speed), (false, 0.0));
        assert_eq!((robot.dribbler_speed, robot.dribbler_force), (0.0, 0.0), "off is no force either");

        let dribbler = Some(Dribbler { speed: 2000.0, force: 1.5 });
        let robot = udp_command(&one(RobotCommand { dribbler, ..driving() }));
        assert_eq!((robot.dribbler_speed, robot.dribbler_force), (2.0, 1.5));
    }

    #[test]
    fn network_robots_are_asked_for_the_speed_of_a_kick() {
        let kick = |kick, cfg: &LinkCfg| {
            let robot = udp_wire(&kicking(kick), cfg);
            assert!(!robot.halt && robot.kick_id == 0, "the link chooses the id");
            (robot.chip, robot.kick_speed)
        };
        let cfg = LinkCfg::default();
        assert_eq!(kick(Kick::Flat { speed: 5000.0 }, &cfg), (false, 5.0));
        assert_eq!(kick(Kick::Flat { speed: 9000.0 }, &cfg), (false, 6.5));
        assert_eq!(kick(Kick::Flat { speed: -100.0 }, &cfg), (false, 0.0));
        assert_eq!(kick(Kick::Chip { distance: -100.0 }, &cfg), (false, 0.0));
        // sqrt(9.81 * 2)
        let (chip, speed) = kick(Kick::Chip { distance: 2000.0 }, &cfg);
        assert!(chip);
        assert_close!(speed, 4.429_447, 1e-5);
        assert_eq!(kick(Kick::Chip { distance: 10_000.0 }, &cfg), (true, 6.5));

        // sqrt(9.81 * 2 / sin 60°)
        let cfg = LinkCfg { chip_angle: Angle::from_deg(30.0), max_kick_speed: 4800.0, ..cfg };
        assert_close!(kick(Kick::Chip { distance: 2000.0 }, &cfg).1, 4.759_75, 1e-5);
        assert_eq!(kick(Kick::Flat { speed: 5000.0 }, &cfg), (false, 4.8));
    }

    #[test]
    fn a_calibration_file_changes_one_robot_and_keeps_the_links_apart() {
        let text = "udp.kickers.chip_by_robot = { 3 = { gain = 1.5, offset = 0.5 } }\n\
                    udp.kickers.flat.gain = 100.0";
        let (cfg, problems) = config::from_text::<LinkCfg>(text);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(cfg.nrf, NrfCfg::default());
        // 40 in TyrSharp's unit is 2 m/s.
        assert_close!(udp_wire(&kicking(chip_of_power(40.0)), &cfg).kick_speed, 3.5, 1e-5);
        assert_close!(udp_wire(&kicking(chip_of_power(60.0)), &cfg).kick_speed, 5.0, 1e-5);
        // The limit holds for the corrected speed: 1.5 * 5 + 0.5, and a bad gain.
        assert_eq!(udp_wire(&kicking(chip_of_power(100.0)), &cfg).kick_speed, 6.5);
        assert_eq!(udp_wire(&kicking(Kick::Flat { speed: 5000.0 }), &cfg).kick_speed, 6.5);
        // The others are not corrected.
        let other = RobotId::from_index(4);
        let mut commands = Commands::default();
        commands.robots.insert(other, RobotCommand { kick: chip_of_power(40.0), ..driving() });
        assert_close!(robot_command(&commands, other, &cfg).kick_speed, 2.0, 1e-5);

        let default = LinkCfg::default();
        let (back, problems) = config::from_text::<LinkCfg>(&config::to_text(&default));
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(back, default);
    }
}
