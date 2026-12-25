use base::msg::{Commands, Kick, RobotCommand};
use base::{Angle, RobotArray, RobotId, TeamColor};
use config::Config;
use proto::robot::{nrf, zmq};
use proto::{grsim, sim};

const MM_PER_M: f32 = 1000.0;

/// m/s².
const GRAVITY: f32 = base::ball::GRAVITY / MM_PER_M;

/// How commands become what each link sends.
///
/// The simulators take physical units. The robots take device units that nobody has written
/// down, so everything under `nrf` and `zmq` is a calibration. The defaults send what TyrSharp
/// sent; they are not measurements.
#[derive(Config, Clone, PartialEq, Debug)]
pub struct LinkCfg {
    /// Limit for the speed at which the ball leaves a robot, flat or chipped, on every link.
    /// The rules allow 6500
    #[config(default = 6500.0, unit = "mm/s", range = 0.0..=10000.0, step = 100.0)]
    pub max_kick_speed: f32,
    /// Elevation at which a chipped ball leaves the robot. In simulation we choose it, and 45°
    /// carries furthest for its speed and is least sensitive to an error in the angle. For real
    /// robots it only scales the chipper gain
    #[config(default = Angle::from_deg(45.0), range = 10.0..=80.0, step = 1.0)]
    pub chip_angle: Angle,
    pub sim: SimCfg,
    pub nrf: NrfCfg,
    pub zmq: ZmqCfg,
}

/// Both simulator protocols.
#[derive(Config, Clone, PartialEq, Debug)]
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
#[derive(Config, Clone, PartialEq, Debug)]
pub struct NrfCfg {
    /// Speed that one unit on the wire stands for. From TyrSharp, unverified
    #[config(default = 22.0, unit = "mm/s", range = 1.0..=1000.0)]
    pub velocity_unit: f32,
    /// Power is a whole number from 0 to 100
    #[config(default = nrf_kickers())]
    pub kickers: KickerCfg,
}

/// The newer robots, reached over ZeroMQ.
#[derive(Config, Clone, PartialEq, Debug)]
pub struct ZmqCfg {
    /// Factor on the speed the robot is asked for. From TyrSharp, which does not say why
    #[config(default = 1.2, range = 0.1..=3.0, step = 0.01)]
    pub velocity_gain: f32,
    /// Power is a number from 0 to 16
    #[config(default = KickerCfg {
        flat: KickCurve { gain: 0.7, offset: 0.0 },
        // The same power for every distance.
        chip: KickCurve { gain: 0.0, offset: 5.0 },
        flat_by_robot: RobotArray::new(),
        chip_by_robot: RobotArray::new(),
    })]
    pub kickers: KickerCfg,
    /// Force on the dribbler from which a ball at the light barrier counts as held
    #[config(default = 1.0, unit = "N", range = 0.0..=20.0, step = 0.1)]
    pub contact_force: f32,
    /// What one unit of the robot's accelerometer stands for. Assumes that it reports m/s²: a
    /// robot at rest then shows 9810 upwards
    #[config(default = 1000.0, unit = "mm/s²")]
    pub imu_acceleration_unit: f32,
    /// What one unit of the robot's gyroscope stands for. Assumes that it reports rad/s
    #[config(default = 1.0, unit = "rad/s")]
    pub imu_gyro_unit: f32,
}

/// The kicker power for a speed: `gain * speed + offset`, limited to what the link takes.
///
/// The speed is that of the ball as it leaves the robot, in m/s. For a chip it follows from
/// the distance `d` and [`LinkCfg::chip_angle`] `a`: `sqrt(g d / sin 2a)`. A line fits this
/// better than the distance, which grows with the square of the speed.
#[derive(Config, Clone, Copy, PartialEq, Debug)]
pub struct KickCurve {
    /// Power per m/s
    #[config(default = 1.0)]
    pub gain: f32,
    /// Power at no speed
    #[config(default = 0.0)]
    pub offset: f32,
}

/// The calibration of both kickers of every robot on one link.
#[derive(Config, Clone, PartialEq, Debug)]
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

/// The command to act on, or `None` when the robot has to halt.
fn active(commands: &Commands, id: RobotId) -> Option<&RobotCommand> {
    let command = commands.robots.get(id).filter(|command| !command.halt)?;
    let kick = match command.kick {
        Kick::None => 0.0,
        Kick::Flat { speed } => speed,
        Kick::Chip { distance } => distance,
    };
    let dribbler = command.dribbler.unwrap_or_default();
    let numbers = [command.velocity.x, command.velocity.y, kick, dribbler.speed, dribbler.force];
    numbers.iter().all(|v| v.is_finite()).then_some(command)
}

/// The speed at which the ball should leave the robot, in m/s, as (flat, chip). At least one
/// of them is 0.
fn launch_speeds(kick: Kick, cfg: &LinkCfg) -> (f32, f32) {
    let max = cfg.max_kick_speed / MM_PER_M;
    match kick {
        Kick::None => (0.0, 0.0),
        Kick::Flat { speed } => ((speed / MM_PER_M).clamp(0.0, max), 0.0),
        Kick::Chip { distance } => {
            let distance = distance.max(0.0) / MM_PER_M;
            let sin_2a = (cfg.chip_angle + cfg.chip_angle).sin();
            (0.0, (GRAVITY * distance / sin_2a).sqrt().min(max))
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

/// A command as both simulator protocols want it. The default is a halt: brake, kicker and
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
    let Some(command) = active(commands, id) else { return SimCommand::default() };
    let facing = command.angle.to_vec();
    let velocity = command.velocity / MM_PER_M;
    let (flat, chip) = launch_speeds(command.kick, cfg);
    let bar = core::f32::consts::TAU * cfg.sim.dribbler_radius;
    SimCommand {
        forward: velocity.dot(facing),
        left: velocity.dot(facing.perp()),
        turn: (command.target_angle - command.angle).rad() * cfg.sim.turn_gain,
        kick_speed: flat + chip,
        kick_angle: if chip > 0.0 { cfg.chip_angle } else { Angle::ZERO },
        dribbler_rpm: command.dribbler.map_or(0.0, |dribbler| dribbler.speed / bar * 60.0),
    }
}

/// Fills `out` with the commands for all 16 robots, for a simulator with the league's
/// simulation protocol. The packet does not name the team: each has its own port.
///
/// A simulator may answer that it does not know some of the robots.
pub fn sim_control(commands: &Commands, cfg: &LinkCfg, out: &mut sim::RobotControl) {
    out.robot_commands.clear();
    out.robot_commands.extend(RobotId::all().map(|id| {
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

/// Fills `out` with the commands for all 16 robots, for grSim's own protocol.
pub fn grsim_commands(commands: &Commands, cfg: &LinkCfg, out: &mut grsim::Commands) {
    // What C++ Tyr sends.
    out.timestamp = 0.0;
    out.isteamyellow = commands.team == TeamColor::Yellow;
    out.robot_commands.clear();
    out.robot_commands.extend(RobotId::all().map(|id| {
        let command = sim_command(commands, id, cfg);
        let kick = command.kick_angle.to_vec() * command.kick_speed;
        grsim::RobotCommand {
            id: id.get().into(),
            kickspeedx: kick.x,
            kickspeedz: kick.y,
            veltangent: command.forward,
            velnormal: command.left,
            velangular: command.turn,
            spinner: command.dribbler_rpm > 0.0,
            wheelsspeed: false,
            ..Default::default()
        }
    }));
}

/// Writes the datagram for the radio base station, a frame for each of the 16 robots and the
/// heartbeat, and returns its length. The protocol has no field for the dribbler.
pub fn nrf_datagram(commands: &Commands, cfg: &LinkCfg, out: &mut [u8; nrf::MAX_DATAGRAM]) -> usize {
    let mut len = 0;
    for id in RobotId::all() {
        let frame = match active(commands, id) {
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

/// The two messages for one of the newer robots, to be sent in this order. The capacitors
/// charge while the robot plays and discharge when it halts.
pub fn zmq_commands(
    commands: &Commands,
    id: RobotId,
    cfg: &LinkCfg,
) -> (zmq::MikonaCommand, zmq::RobotCommand) {
    /// The end of the slider in TyrSharp's bench tool. No limit is documented.
    const MAX_POWER: f32 = 16.0;
    let Some(command) = active(commands, id) else {
        return (
            zmq::MikonaCommand { discharge: true, ..Default::default() },
            zmq::RobotCommand { halted: true, ..Default::default() },
        );
    };
    let velocity = command.velocity / MM_PER_M * cfg.zmq.velocity_gain;
    let (flat, chip) = cfg.zmq.kickers.powers(id, launch_speeds(command.kick, cfg), MAX_POWER);
    let dribbler = command.dribbler.unwrap_or_default();
    let robot = zmq::RobotCommand {
        halted: false,
        vx: velocity.x,
        vy: velocity.y,
        current_angle: command.angle.deg(),
        target_angle: command.target_angle.deg(),
        // Crossed, because both TyrSharp and C++ Tyr fire the flat kicker through the field
        // that the firmware calls `chip`, and the chipper through `shoot`. Only a robot can
        // tell whether that is right, and this is the one place to change it.
        chip: flat,
        shoot: chip,
        dribbler_speed: dribbler.speed / MM_PER_M,
        dribbler_force: dribbler.force,
    };
    (zmq::MikonaCommand { charge: true, ..Default::default() }, robot)
}

#[cfg(test)]
mod tests {
    use base::Vec2;
    use base::msg::Dribbler;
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
        sim_control(&one(driving()), &LinkCfg::default(), &mut out);
        sim_control(commands, &LinkCfg::default(), &mut out);
        assert!(out.robot_commands.iter().map(|c| c.id).eq(0..16));
        out.robot_commands
    }

    fn local(command: &sim::RobotCommand) -> sim::MoveLocalVelocity {
        match command.move_command.as_ref().unwrap().command.unwrap() {
            sim::MoveCommand::LocalVelocity(velocity) => velocity,
            other => panic!("{other:?}"),
        }
    }

    fn grsim_wire(commands: &Commands) -> grsim::Commands {
        let mut out = grsim::Commands::default();
        grsim_commands(commands, &LinkCfg::default(), &mut out);
        assert!(out.robot_commands.iter().map(|c| c.id).eq(0..16));
        out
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

    fn zmq_wire(commands: &Commands) -> zmq::RobotCommand {
        zmq_commands(commands, ID, &LinkCfg::default()).1
    }

    /// `true` when every link tells the robot `ID` to halt.
    fn halted_everywhere(commands: &Commands) -> bool {
        let sim = sim_wire(commands)[ID.index()];
        let zero = sim::MoveLocalVelocity { forward: 0.0, left: 0.0, angular: 0.0 };
        let sim_halt = local(&sim) == zero && sim.kick_speed == Some(0.0) && sim.dribbler_speed == Some(0.0);
        let grsim = grsim_wire(commands).robot_commands[ID.index()];
        let grsim_halt = grsim == grsim::RobotCommand { id: 3, ..Default::default() };
        let nrf_halt = nrf_wire(commands)[ID.index()] == nrf::Frame::Halt { robot: 3 };
        let (mikona, robot) = zmq_commands(commands, ID, &LinkCfg::default());
        let zmq_halt = robot == zmq::RobotCommand { halted: true, ..Default::default() }
            && mikona == zmq::MikonaCommand { discharge: true, ..Default::default() };
        assert!(sim_halt == grsim_halt && sim_halt == nrf_halt && sim_halt == zmq_halt, "{commands:?}");
        sim_halt
    }

    #[test]
    fn everything_that_is_not_a_good_command_is_a_halt() {
        assert!(!halted_everywhere(&one(driving())));
        assert!(halted_everywhere(&Commands::default()));
        assert!(halted_everywhere(&one(RobotCommand::HALT)));
        assert!(halted_everywhere(&one(RobotCommand { halt: true, ..driving() })));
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
        let packet = grsim_wire(&one(command));
        assert!(!packet.isteamyellow);
        let grsim = packet.robot_commands[3];
        assert_eq!(
            (grsim.veltangent, grsim.velnormal, grsim.velangular),
            (sim.forward, sim.left, sim.angular)
        );
        assert!(!grsim.wheelsspeed && !grsim.spinner);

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

        let flat = grsim_wire(&kicking(Kick::Flat { speed: 3000.0 })).robot_commands[3];
        assert_eq!((flat.kickspeedx, flat.kickspeedz), (3.0, 0.0));
        let chip = grsim_wire(&kicking(Kick::Chip { distance: 2000.0 })).robot_commands[3];
        assert_close!(chip.kickspeedx, 3.132_092, 1e-5);
        assert_close!(chip.kickspeedz, 3.132_092, 1e-5);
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
        assert!(grsim_wire(&commands).robot_commands[3].spinner);
        let reversed = Some(Dribbler { speed: -2000.0, force: 2.0 });
        assert!(
            !grsim_wire(&one(RobotCommand { dribbler: reversed, ..driving() })).robot_commands[3].spinner
        );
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

    /// Worked out by hand from `Sender/ZmqRobotSender.cs`.
    #[test]
    fn network_robots_match_tyrsharp() {
        let commands = kicking(Kick::Flat { speed: 5000.0 });
        let (mikona, robot) = zmq_commands(&commands, ID, &LinkCfg::default());
        assert_eq!(mikona, zmq::MikonaCommand { charge: true, ..Default::default() });
        assert!(!robot.halted);
        assert_close!(robot.vx, 2.64, 1e-6);
        assert_close!(robot.vy, -0.66, 1e-6);
        assert_eq!((robot.current_angle, robot.target_angle), (-45.0, 90.0));
        assert_close!(robot.chip, 3.5, 1e-6);
        assert_eq!((robot.shoot, robot.dribbler_speed, robot.dribbler_force), (0.0, 0.0, 0.0));

        for power in [35.0, 50.0, 80.0, 150.0] {
            let robot = zmq_wire(&kicking(chip_of_power(power)));
            assert_eq!((robot.shoot, robot.chip), (5.0, 0.0));
        }
        let robot = zmq_wire(&one(driving()));
        assert_eq!((robot.shoot, robot.chip), (0.0, 0.0));

        // The AI's 2 is now 2000 mm/s.
        let dribbler = Some(Dribbler { speed: 2000.0, force: 1.5 });
        let robot = zmq_wire(&one(RobotCommand { dribbler, ..driving() }));
        assert_eq!((robot.dribbler_speed, robot.dribbler_force), (2.0, 1.5));
    }

    #[test]
    fn a_calibration_file_changes_one_robot_and_keeps_the_links_apart() {
        let text = "zmq.kickers.chip_by_robot = { 3 = { gain = 2.0, offset = 1.0 } }\n\
                    zmq.kickers.flat.gain = 100.0";
        let (cfg, problems) = config::from_text::<LinkCfg>(text);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(cfg.nrf, NrfCfg::default());
        // 40 in TyrSharp's unit is 2 m/s.
        let commands = kicking(chip_of_power(40.0));
        assert_close!(zmq_commands(&commands, ID, &cfg).1.shoot, 5.0, 1e-5);
        let commands = kicking(chip_of_power(60.0));
        assert_close!(zmq_commands(&commands, ID, &cfg).1.shoot, 7.0, 1e-5);
        // A bad gain stops at the limit.
        assert_eq!(zmq_commands(&kicking(Kick::Flat { speed: 5000.0 }), ID, &cfg).1.chip, 16.0);

        let default = LinkCfg::default();
        let (back, problems) = config::from_text::<LinkCfg>(&config::to_text(&default));
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(back, default);
    }
}
