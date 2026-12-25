//! Datagrams of the newer robots. `docs/robot-link.md` is the specification that the firmware is
//! written from; this file is the same thing as code, and the two must say the same.
//!
//! Every datagram starts with [`MAGIC`], [`VERSION`], a type and the robot's id. Integers and
//! numbers are little-endian, numbers are IEEE 754 single precision, and units are SI. A datagram
//! may be longer than its type's `LEN`: what follows is ignored, so that fields can be added at
//! the end without a new version.
//!
//! [`Firmware`] is the robot's side of the rules, as the specification states them. It is the
//! robot in our tests.

use super::robot_id;
use crate::Error;

/// The first two bytes of every datagram.
pub const MAGIC: [u8; 2] = *b"IM";
pub const VERSION: u8 = 1;

/// Robots broadcast their [`Beacon`] to this UDP port.
pub const DISCOVERY_PORT: u16 = 5669;
/// Robots take a [`Command`] on this UDP port, and send their [`Status`] from it.
pub const COMMAND_PORT: u16 = 5671;

/// A robot broadcasts a beacon this often.
pub const BEACON_PERIOD_MS: u64 = 200;
/// A robot that takes commands reports this often.
pub const STATUS_PERIOD_MS: u64 = 10;
/// A robot that has accepted no command for this long stops, and then takes commands from anybody.
pub const LINK_TIMEOUT_MS: u64 = 100;
/// A robot that has accepted no command for this long reports no more, and one that has accepted
/// none that says to charge discharges its kicker. People may be about to pick it up, and nobody
/// is there to tell it.
pub const IDLE_TIMEOUT_MS: u64 = 1000;

const BEACON: u8 = 1;
const COMMAND: u8 = 2;
const STATUS: u8 = 3;

/// Whether sequence number `seq` comes after `than`, also across the wrap from `u32::MAX` to 0.
pub fn newer(seq: u32, than: u32) -> bool {
    (seq.wrapping_sub(than) as i32) > 0
}

fn put_header(out: &mut [u8], kind: u8, robot: u8) {
    out[..2].copy_from_slice(&MAGIC);
    out[2] = VERSION;
    out[3] = kind;
    out[4] = robot;
}

/// The first `len` bytes of a datagram of type `kind`, and the robot it names.
fn open<'a, const LEN: usize>(
    buf: &'a [u8],
    kind: u8,
    what: &'static str,
) -> Result<(&'a [u8; LEN], u8), Error> {
    let Some(&[m0, m1, version, got, robot]) = buf.first_chunk() else {
        return Err(Error::Length(what));
    };
    if [m0, m1] != MAGIC {
        return Err(Error::Value("robot datagram magic"));
    }
    if version != VERSION {
        return Err(Error::Value("robot datagram version"));
    }
    if got != kind {
        return Err(Error::Value("robot datagram type"));
    }
    let bytes = buf.first_chunk().ok_or(Error::Length(what))?;
    Ok((bytes, robot_id(robot)?))
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn f32_at(bytes: &[u8], at: usize) -> f32 {
    f32::from_bits(u32_at(bytes, at))
}

fn put_u32(out: &mut [u8], at: usize, value: u32) {
    out[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_f32(out: &mut [u8], at: usize, value: f32) {
    put_u32(out, at, value.to_bits());
}

/// The broadcast by which a robot says that it is there. The sender's address is the robot's.
///
/// | Bytes | Content |
/// |---|---|
/// | 0..2 | `"IM"` |
/// | 2 | version, 1 |
/// | 3 | type, 1 |
/// | 4 | robot id, 0 to 15 |
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Beacon {
    pub robot: u8,
}

impl Beacon {
    pub const LEN: usize = 5;

    pub fn encode(&self, out: &mut [u8]) -> usize {
        put_header(out, BEACON, self.robot);
        Self::LEN
    }

    pub fn decode(buf: &[u8]) -> Result<Self, Error> {
        let (_, robot) = open::<{ Self::LEN }>(buf, BEACON, "robot beacon")?;
        Ok(Self { robot })
    }
}

/// Everything one robot is to do, complete in each datagram: the newest replaces the one before.
///
/// | Bytes | Content |
/// |---|---|
/// | 0..5 | header, type 2 |
/// | 5 | flags: 1 `halt`, 2 `charge`, 4 `discharge`, 8 `chip` |
/// | 6 | `kick_id` |
/// | 7 | zero |
/// | 8..12 | `session` |
/// | 12..16 | `seq` |
/// | 16..44 | `vx`, `vy`, `current_angle`, `target_angle`, `kick_speed`, `dribbler_speed`, `dribbler_force` |
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Command {
    pub robot: u8,
    /// Names the program that sends, and differs from one start of it to the next. A robot obeys
    /// one session at a time.
    pub session: u32,
    /// Goes up by one with every command to this robot, so that the robot can drop one that
    /// arrives after a newer one. Compare with [`newer`].
    pub seq: u32,
    /// Stop and stay stopped, dribbler off, no kick. The numbers below mean nothing then.
    pub halt: bool,
    /// Charge the kicker's capacitors and keep them charged.
    pub charge: bool,
    /// Empty them, because people may handle the robot. It wins over `charge`. With neither the
    /// capacitors are left as they are, which is for a robot that is not playing just now.
    pub discharge: bool,
    /// 0 is no kick. Any other value arms one kick: the robot fires once when the ball is at the
    /// kicker, and not again until the id changes.
    pub kick_id: u8,
    /// The kick goes through the air and not along the ground.
    pub chip: bool,
    /// m/s at which the ball is to leave the robot, along the ground or up the chipper's ramp.
    pub kick_speed: f32,
    /// m/s, in the frame of the field as the cameras see it. The robot turns it into its own
    /// frame with `current_angle`.
    pub vx: f32,
    pub vy: f32,
    /// Radians, counter-clockwise from field +x: where the robot faces now, by our estimate.
    pub current_angle: f32,
    /// Radians: where it is to face. The robot turns there by its own controller.
    pub target_angle: f32,
    /// m/s at the surface of the dribbler bar. Positive pulls the ball in, 0 is off.
    pub dribbler_speed: f32,
    /// Newtons: the most that the bar may pull on the ball with.
    pub dribbler_force: f32,
}

const HALT: u8 = 1;
const CHARGE: u8 = 2;
const DISCHARGE: u8 = 4;
const CHIP: u8 = 8;

impl Command {
    pub const LEN: usize = 44;

    fn numbers(&mut self) -> [&mut f32; 7] {
        [
            &mut self.vx,
            &mut self.vy,
            &mut self.current_angle,
            &mut self.target_angle,
            &mut self.kick_speed,
            &mut self.dribbler_speed,
            &mut self.dribbler_force,
        ]
    }

    /// A command with a number that is not finite is sent as a halt that does not charge: nothing
    /// in a broken command is to be relied on, except that it may say to discharge.
    pub fn encode(&self, out: &mut [u8]) -> usize {
        let mut command = *self;
        let broken = command.numbers().iter().any(|v| !v.is_finite());
        if command.halt || broken {
            let Self { robot, session, seq, charge, discharge, .. } = command;
            let charge = charge && !broken;
            command = Self { robot, session, seq, charge, discharge, halt: true, ..Self::default() };
        }
        let out = &mut out[..Self::LEN];
        put_header(out, COMMAND, command.robot);
        let flags = [
            (command.halt, HALT),
            (command.charge, CHARGE),
            (command.discharge, DISCHARGE),
            (command.chip, CHIP),
        ];
        out[5] = flags.iter().fold(0, |flags, (on, bit)| flags | if *on { *bit } else { 0 });
        out[6] = command.kick_id;
        out[7] = 0;
        put_u32(out, 8, command.session);
        put_u32(out, 12, command.seq);
        for (i, value) in command.numbers().into_iter().enumerate() {
            put_f32(out, 16 + 4 * i, *value);
        }
        Self::LEN
    }

    pub fn decode(buf: &[u8]) -> Result<Self, Error> {
        let (bytes, robot) = open::<{ Self::LEN }>(buf, COMMAND, "robot command")?;
        let flags = bytes[5];
        let mut command = Self {
            robot,
            session: u32_at(bytes, 8),
            seq: u32_at(bytes, 12),
            halt: flags & HALT != 0,
            charge: flags & CHARGE != 0,
            discharge: flags & DISCHARGE != 0,
            kick_id: bytes[6],
            chip: flags & CHIP != 0,
            ..Self::default()
        };
        for (i, value) in command.numbers().into_iter().enumerate() {
            *value = f32_at(bytes, 16 + 4 * i);
        }
        if command.numbers().iter().any(|v| !v.is_finite()) {
            return Err(Error::Value("robot command"));
        }
        Ok(command)
    }
}

/// What the kicker's capacitors are doing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum KickerState {
    /// Neither charged nor on the way.
    #[default]
    Idle = 0,
    Charging = 1,
    /// Ready to kick.
    Charged = 2,
    Discharging = 3,
}

/// The dribbler and the four wheels.
pub const MOTORS: usize = 5;

/// What a robot reports, complete in each datagram.
///
/// | Bytes | Content |
/// |---|---|
/// | 0..5 | header, type 3 |
/// | 5 | flags: 1 `ball`, 2 `link_lost` |
/// | 6 | `kick_id` |
/// | 7 | `kicker` |
/// | 8..12 | `session` |
/// | 12..16 | `seq` |
/// | 16..20 | `command_seq` |
/// | 20 | `kicker_faults` |
/// | 21..24 | zero |
/// | 24..40 | `battery`, `kicker_voltage`, `dribbler_force`, `temperature` |
/// | 40..64 | `acceleration` x, y, z, `angular_velocity` x, y, z |
/// | 64..104 | `motor_target` 0 to 4, `motor_actual` 0 to 4 |
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Status {
    pub robot: u8,
    /// The session of the last command the robot accepted: whom it obeys.
    pub session: u32,
    /// Goes up by one with every status since the robot started.
    pub seq: u32,
    /// The `seq` of the last command the robot accepted.
    pub command_seq: u32,
    /// The ball interrupts the light barrier at the kicker.
    pub ball: bool,
    /// No command was accepted for [`LINK_TIMEOUT_MS`], so the robot has stopped.
    pub link_lost: bool,
    /// The `kick_id` of the last kick fired in this session, 0 for none.
    pub kick_id: u8,
    pub kicker: KickerState,
    /// A set of the `FAULT_` bits below.
    pub kicker_faults: u8,
    /// Volts.
    pub battery: f32,
    /// Volts across the kicker's capacitors.
    pub kicker_voltage: f32,
    /// Newtons that the ball pulls on the dribbler bar with.
    pub dribbler_force: f32,
    /// Degrees Celsius, of the electronics.
    pub temperature: f32,
    /// m/s² in the robot's own frame: x forward, y left, z up. At rest z is 9.81.
    pub acceleration: [f32; 3],
    /// rad/s about the same axes.
    pub angular_velocity: [f32; 3],
    /// rad/s that each motor is asked for. 0 is the dribbler, 1 to 4 are the wheels.
    pub motor_target: [f32; MOTORS],
    /// rad/s that each motor turns at.
    pub motor_actual: [f32; MOTORS],
}

const BALL: u8 = 1;
const LINK_LOST: u8 = 2;

impl Status {
    pub const LEN: usize = 104;

    /// The kicker's board reports a fault, named by the other bits if it can.
    pub const FAULT: u8 = 1;
    pub const FAULT_INVALID_COMMAND: u8 = 2;
    pub const FAULT_CHARGE_TIMEOUT: u8 = 4;
    pub const FAULT_DISCHARGE_STUCK: u8 = 8;
    /// The flat kicker fired and the voltage did not fall.
    pub const FAULT_FLAT_NO_DROP: u8 = 16;
    /// The chipper fired and the voltage did not fall.
    pub const FAULT_CHIP_NO_DROP: u8 = 32;

    fn numbers(&mut self) -> impl Iterator<Item = &mut f32> {
        let scalars =
            [&mut self.battery, &mut self.kicker_voltage, &mut self.dribbler_force, &mut self.temperature];
        scalars
            .into_iter()
            .chain(&mut self.acceleration)
            .chain(&mut self.angular_velocity)
            .chain(&mut self.motor_target)
            .chain(&mut self.motor_actual)
    }

    /// Sends the numbers as they are: a reading that is not finite is the receiver's to refuse.
    pub fn encode(&self, out: &mut [u8]) -> usize {
        let mut status = *self;
        let out = &mut out[..Self::LEN];
        put_header(out, STATUS, status.robot);
        out[5] = if status.ball { BALL } else { 0 } | if status.link_lost { LINK_LOST } else { 0 };
        out[6] = status.kick_id;
        out[7] = status.kicker as u8;
        put_u32(out, 8, status.session);
        put_u32(out, 12, status.seq);
        put_u32(out, 16, status.command_seq);
        out[20] = status.kicker_faults;
        out[21..24].fill(0);
        for (i, value) in status.numbers().enumerate() {
            put_f32(out, 24 + 4 * i, *value);
        }
        Self::LEN
    }

    pub fn decode(buf: &[u8]) -> Result<Self, Error> {
        let (bytes, robot) = open::<{ Self::LEN }>(buf, STATUS, "robot status")?;
        let flags = bytes[5];
        let mut status = Self {
            robot,
            session: u32_at(bytes, 8),
            seq: u32_at(bytes, 12),
            command_seq: u32_at(bytes, 16),
            ball: flags & BALL != 0,
            link_lost: flags & LINK_LOST != 0,
            kick_id: bytes[6],
            kicker: match bytes[7] {
                0 => KickerState::Idle,
                1 => KickerState::Charging,
                2 => KickerState::Charged,
                3 => KickerState::Discharging,
                _ => return Err(Error::Value("robot kicker state")),
            },
            kicker_faults: bytes[20],
            ..Self::default()
        };
        for (i, value) in status.numbers().enumerate() {
            *value = f32_at(bytes, 24 + 4 * i);
        }
        if status.numbers().any(|v| !v.is_finite()) {
            return Err(Error::Value("robot status"));
        }
        Ok(status)
    }
}

/// What to do with the kicker's capacitors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Capacitors {
    Charge,
    /// Neither charge nor discharge.
    Leave,
    Discharge,
}

/// A kick that the robot fires now.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Kick {
    pub chip: bool,
    /// m/s.
    pub speed: f32,
}

/// The robot's side of the link: which commands it accepts, when it stops by itself, and when it
/// kicks. Times are milliseconds on the robot's own clock, which never goes back.
#[derive(Clone, Copy, Debug)]
pub struct Firmware {
    robot: u8,
    /// The last command accepted and when, if there ever was one.
    accepted: Option<(u64, Command)>,
    /// When a command last said to charge.
    charge_at: Option<u64>,
    /// The `kick_id` of the last kick fired in this session.
    fired: u8,
    statuses: u32,
}

impl Firmware {
    pub fn new(robot: u8) -> Self {
        Self { robot, accepted: None, charge_at: None, fired: 0, statuses: 0 }
    }

    /// Takes in a datagram that arrived on the command port. True when it is the command to obey
    /// from now on; the caller then notes its sender as the one to report to.
    pub fn on_datagram(&mut self, now: u64, datagram: &[u8]) -> bool {
        let Ok(command) = Command::decode(datagram) else { return false };
        if command.robot != self.robot {
            return false;
        }
        match &self.accepted {
            // From whom it obeys: only what is newer, however long ago the last one was.
            Some((_, last)) if last.session == command.session => {
                if !newer(command.seq, last.seq) {
                    return false;
                }
            }
            // From somebody else: only once the one it obeys has gone silent.
            Some((at, _)) if now - at <= LINK_TIMEOUT_MS => return false,
            _ => self.fired = 0,
        }
        self.accepted = Some((now, command));
        if command.charge {
            self.charge_at = Some(now);
        }
        true
    }

    /// Somebody commands the robot: a command was accepted within [`LINK_TIMEOUT_MS`].
    pub fn linked(&self, now: u64) -> bool {
        self.silent_for(now).is_some_and(|silent_for| silent_for <= LINK_TIMEOUT_MS)
    }

    fn silent_for(&self, now: u64) -> Option<u64> {
        self.accepted.map(|(at, _)| now - at)
    }

    /// What to do now. `None` is to stop: there is no command, it is a halt, or it is too old.
    pub fn command(&self, now: u64) -> Option<&Command> {
        let (_, command) = self.accepted.as_ref()?;
        (self.linked(now) && !command.halt).then_some(command)
    }

    /// What to do with the capacitors now. They hold a charge only for [`IDLE_TIMEOUT_MS`] after
    /// the last command that said to charge. A robot that hears nothing for longer, or only halts,
    /// is one that people may pick up.
    pub fn capacitors(&self, now: u64) -> Capacitors {
        let told = self.charge_at.is_some_and(|at| now - at <= IDLE_TIMEOUT_MS);
        match &self.accepted {
            Some((_, command)) if told && !command.discharge => {
                if command.charge {
                    Capacitors::Charge
                } else {
                    Capacitors::Leave
                }
            }
            _ => Capacitors::Discharge,
        }
    }

    /// Call while the ball is at the kicker. Returns the kick to fire, once for each `kick_id`.
    pub fn kick(&mut self, now: u64) -> Option<Kick> {
        let command = *self.command(now)?;
        let armed = command.kick_id != 0 && command.kick_id != self.fired && command.kick_speed > 0.0;
        armed.then(|| {
            self.fired = command.kick_id;
            Kick { chip: command.chip, speed: command.kick_speed }
        })
    }

    /// Call every [`STATUS_PERIOD_MS`] with the readings. Returns the status to send to whoever
    /// sent the last accepted command, or `None` when there is nobody to report to.
    pub fn status(&mut self, now: u64, readings: &Status) -> Option<Status> {
        let silent_for = self.silent_for(now).filter(|silent_for| *silent_for <= IDLE_TIMEOUT_MS)?;
        let (_, command) = self.accepted.as_ref()?;
        self.statuses = self.statuses.wrapping_add(1);
        Some(Status {
            robot: self.robot,
            session: command.session,
            seq: self.statuses,
            command_seq: command.seq,
            link_lost: silent_for > LINK_TIMEOUT_MS,
            kick_id: self.fired,
            ..*readings
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Xorshift(u64);

    impl Xorshift {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn float(&mut self) -> f32 {
            (self.next() % 20_001) as f32 / 100.0 - 100.0
        }
    }

    fn driving() -> Command {
        Command {
            robot: 7,
            session: 0x1122_3344,
            seq: 0x0102_0304,
            halt: false,
            charge: true,
            discharge: false,
            kick_id: 9,
            chip: true,
            kick_speed: 4.5,
            vx: 1.25,
            vy: -2.0,
            current_angle: 0.5,
            target_angle: -1.5,
            dribbler_speed: 2.0,
            dribbler_force: 5.0,
        }
    }

    fn bytes(command: &Command) -> [u8; Command::LEN] {
        let mut out = [0xaa; Command::LEN];
        assert_eq!(command.encode(&mut out), Command::LEN);
        out
    }

    /// The bytes that `docs/robot-link.md` prints after `intro` in its examples, which the firmware
    /// is tested with.
    fn documented(intro: &str) -> Vec<u8> {
        let doc = include_str!("../../../../docs/robot-link.md");
        let (_, examples) = doc.split_once("## Examples").unwrap();
        let (_, rest) = examples.split_once(intro).unwrap();
        let bytes = rest.split('`').find(|text| text.trim_start().starts_with("49 4d")).unwrap();
        bytes.split_whitespace().map(|byte| u8::from_str_radix(byte, 16).unwrap()).collect()
    }

    /// The bytes in this test and the next two are worked out by hand from the tables in
    /// `docs/robot-link.md`.
    #[test]
    fn beacon_layout() {
        let mut out = [0xaa; Beacon::LEN];
        assert_eq!(Beacon { robot: 7 }.encode(&mut out), 5);
        assert_eq!(out, [b'I', b'M', 1, 1, 7]);
        assert_eq!(out[..], documented("A beacon of robot"));
        assert_eq!(Beacon::decode(&out), Ok(Beacon { robot: 7 }));
        assert_eq!(Beacon::decode(b"IM\x01\x01\x0fmore"), Ok(Beacon { robot: 15 }));
    }

    #[test]
    fn command_layout() {
        #[rustfmt::skip]
        let expected = [
            b'I', b'M', 1, 2, 7,
            10, // charge and chip
            9, 0,
            0x44, 0x33, 0x22, 0x11,
            0x04, 0x03, 0x02, 0x01,
            0x00, 0x00, 0xa0, 0x3f, // 1.25
            0x00, 0x00, 0x00, 0xc0, // -2
            0x00, 0x00, 0x00, 0x3f, // 0.5
            0x00, 0x00, 0xc0, 0xbf, // -1.5
            0x00, 0x00, 0x90, 0x40, // 4.5
            0x00, 0x00, 0x00, 0x40, // 2
            0x00, 0x00, 0xa0, 0x40, // 5
        ];
        assert_eq!(bytes(&driving()), expected);
        assert_eq!(expected[..], documented("A command to robot"));
        assert_eq!(Command::decode(&expected), Ok(driving()));
    }

    #[test]
    fn status_layout() {
        let status = Status {
            robot: 3,
            session: 0x1122_3344,
            seq: 5,
            command_seq: 0x0102_0304,
            ball: true,
            link_lost: true,
            kick_id: 9,
            kicker: KickerState::Charged,
            kicker_faults: Status::FAULT | Status::FAULT_CHIP_NO_DROP,
            battery: 24.5,
            kicker_voltage: 180.0,
            dribbler_force: 1.5,
            temperature: 41.5,
            acceleration: [0.0, 0.25, 9.81],
            angular_velocity: [0.0, 0.0, -2.0],
            motor_target: [1.0, 2.0, 3.0, 4.0, 5.0],
            motor_actual: [-1.0, -2.0, -3.0, -4.0, -5.0],
        };
        let mut out = [0xaa; Status::LEN];
        assert_eq!(status.encode(&mut out), 104);
        assert_eq!(out[..], documented("A status of robot"));
        #[rustfmt::skip]
        let head = [
            b'I', b'M', 1, 3, 3,
            3, 9, 2,
            0x44, 0x33, 0x22, 0x11,
            5, 0, 0, 0,
            0x04, 0x03, 0x02, 0x01,
            33, 0, 0, 0,
            0x00, 0x00, 0xc4, 0x41, // 24.5
            0x00, 0x00, 0x34, 0x43, // 180
        ];
        assert_eq!(out[..head.len()], head);
        assert_eq!(out[48..52], 9.81f32.to_le_bytes(), "acceleration z");
        assert_eq!(out[60..64], (-2.0f32).to_le_bytes(), "angular velocity z");
        assert_eq!(out[64..68], 1.0f32.to_le_bytes(), "the first target");
        assert_eq!(out[100..104], (-5.0f32).to_le_bytes(), "the last actual");
        assert_eq!(Status::decode(&out), Ok(status));
    }

    #[test]
    fn datagrams_survive_the_wire() {
        let seed = 0x5eed;
        let mut rng = Xorshift(seed);
        for step in 0..5000 {
            let bits = rng.next();
            let command = Command {
                robot: (bits % 16) as u8,
                session: rng.next() as u32,
                seq: rng.next() as u32,
                halt: false,
                charge: bits & 16 != 0,
                discharge: bits & 64 != 0,
                kick_id: (bits >> 8) as u8,
                chip: bits & 32 != 0,
                kick_speed: rng.float(),
                vx: rng.float(),
                vy: rng.float(),
                current_angle: rng.float(),
                target_angle: rng.float(),
                dribbler_speed: rng.float(),
                dribbler_force: rng.float(),
            };
            assert_eq!(Command::decode(&bytes(&command)), Ok(command), "seed {seed:#x}, step {step}");

            let mut status = Status {
                robot: (bits % 16) as u8,
                session: rng.next() as u32,
                seq: rng.next() as u32,
                command_seq: rng.next() as u32,
                ball: bits & 16 != 0,
                link_lost: bits & 32 != 0,
                kick_id: (bits >> 8) as u8,
                kicker: [
                    KickerState::Idle,
                    KickerState::Charging,
                    KickerState::Charged,
                    KickerState::Discharging,
                ][(bits >> 16) as usize % 4],
                kicker_faults: (bits >> 24) as u8,
                ..Status::default()
            };
            status.numbers().for_each(|value| *value = rng.float());
            let mut out = [0; Status::LEN + 3];
            status.encode(&mut out);
            assert_eq!(Status::decode(&out), Ok(status), "seed {seed:#x}, step {step}");
        }
    }

    #[test]
    fn a_halt_carries_nothing_else() {
        let halt = Command { halt: true, ..driving() };
        let sent = Command::decode(&bytes(&halt)).unwrap();
        let Command { robot, session, seq, .. } = driving();
        assert_eq!(sent, Command { robot, session, seq, halt: true, charge: true, ..Command::default() });
    }

    #[test]
    fn a_command_that_is_not_finite_is_a_halt() {
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            for i in 0..7 {
                let mut command = driving();
                *command.numbers()[i] = bad;
                let sent = Command::decode(&bytes(&command)).unwrap();
                assert!(sent.halt && !sent.charge && !sent.discharge && sent.kick_id == 0, "{sent:?}");
                assert_eq!((sent.session, sent.seq), (command.session, command.seq));
                command.discharge = true;
                assert!(Command::decode(&bytes(&command)).unwrap().discharge, "that much it may say");

                // Somebody else's sender may not be as careful.
                let mut raw = bytes(&driving());
                raw[16 + 4 * i..20 + 4 * i].copy_from_slice(&bad.to_le_bytes());
                assert_eq!(Command::decode(&raw), Err(Error::Value("robot command")));
            }
        }
        let mut raw = [0; Status::LEN];
        Status::default().encode(&mut raw);
        assert!(Status::decode(&raw).is_ok());
        raw[100..104].copy_from_slice(&f32::NAN.to_le_bytes());
        assert_eq!(Status::decode(&raw), Err(Error::Value("robot status")));
    }

    #[test]
    fn bad_datagrams_are_refused() {
        let good = bytes(&driving());
        assert_eq!(Command::decode(&good[..43]), Err(Error::Length("robot command")));
        assert_eq!(Command::decode(&good[..4]), Err(Error::Length("robot command")));
        assert_eq!(Command::decode(b""), Err(Error::Length("robot command")));
        let with = |at: usize, value: u8| {
            let mut bad = good;
            bad[at] = value;
            Command::decode(&bad)
        };
        assert_eq!(with(0, b'X'), Err(Error::Value("robot datagram magic")));
        assert_eq!(with(2, 2), Err(Error::Value("robot datagram version")));
        assert_eq!(with(3, 3), Err(Error::Value("robot datagram type")));
        assert_eq!(with(4, 16), Err(Error::Value("robot id")));
        // A longer one is from a sender that knows more fields.
        let mut longer = good.to_vec();
        longer.extend([1, 2, 3, 4]);
        assert_eq!(Command::decode(&longer), Ok(driving()));
        // Bits and bytes that mean nothing yet are ignored.
        assert_eq!(with(5, 0xfa), Ok(driving()));
        assert_eq!(with(7, 0xff), Ok(driving()));

        assert_eq!(Beacon::decode(b"IM\x01\x01"), Err(Error::Length("robot beacon")));
        assert_eq!(Beacon::decode(b"RBCN\x01"), Err(Error::Value("robot datagram magic")));
        assert_eq!(Beacon::decode(b"IM\x01\x01\x10"), Err(Error::Value("robot id")));
        assert_eq!(Beacon::decode(&good), Err(Error::Value("robot datagram type")));

        let mut status = [0; Status::LEN];
        Status::default().encode(&mut status);
        assert_eq!(Status::decode(&status[..103]), Err(Error::Length("robot status")));
        status[7] = 4;
        assert_eq!(Status::decode(&status), Err(Error::Value("robot kicker state")));
    }

    #[test]
    fn sequence_numbers_wrap() {
        assert!(newer(1, 0) && newer(0, u32::MAX) && newer(5, u32::MAX - 5));
        assert!(!newer(0, 0) && !newer(0, 1) && !newer(u32::MAX, 0));
        assert!(newer(1 << 31, 1) && !newer(1 << 31, 0), "half the range ahead is the limit");
    }

    fn robot() -> Firmware {
        Firmware::new(7)
    }

    fn take(robot: &mut Firmware, now: u64, command: Command) -> bool {
        robot.on_datagram(now, &bytes(&command))
    }

    fn from(session: u32, seq: u32) -> Command {
        Command { session, seq, kick_id: 0, ..driving() }
    }

    #[test]
    fn a_robot_obeys_the_newest_command_of_one_session() {
        let mut robot = robot();
        assert_eq!(robot.command(0), None);
        assert!(take(&mut robot, 0, from(1, 10)));
        assert!(!take(&mut robot, 1, from(1, 10)), "a copy");
        assert!(!take(&mut robot, 1, from(1, 9)), "one that was overtaken");
        assert!(take(&mut robot, 2, Command { vx: 3.0, ..from(1, 12) }), "a gap is a lost command");
        assert!(!take(&mut robot, 3, from(1, 11)));
        assert_eq!(robot.command(3).map(|command| command.vx), Some(3.0));

        assert!(!take(&mut robot, 4, Command { robot: 8, ..from(1, 13) }), "for another robot");
        assert!(!robot.on_datagram(4, &bytes(&from(1, 13))[..40]));
        assert!(!take(&mut robot, 50, from(2, 1000)), "a second program, while the first one sends");
        assert!(!take(&mut robot, 102, from(2, 1001)), "100 ms is not yet silence");
        assert!(take(&mut robot, 103, from(2, 5)), "and then anybody may, with any number");
        assert!(!take(&mut robot, 104, from(1, 14)), "now the first one has to wait");
    }

    #[test]
    fn a_robot_stops_when_the_commands_do() {
        let mut robot = robot();
        assert!(take(&mut robot, 1000, from(1, 1)));
        assert_eq!(Firmware::new(7).capacitors(0), Capacitors::Discharge, "nobody has said to charge");
        assert!(robot.command(1100).is_some());
        assert!(robot.command(1101).is_none(), "stopped");
        assert_eq!(robot.capacitors(2000), Capacitors::Charge, "and charged for a while yet");
        assert_eq!(robot.capacitors(2001), Capacitors::Discharge);
        // Its own session may go on at any time, but not with what it sent before.
        assert!(!take(&mut robot, 5000, from(1, 1)));
        assert!(take(&mut robot, 5000, from(1, 2)));
        assert!(robot.command(5000).is_some());
        assert_eq!(robot.capacitors(5000), Capacitors::Charge);

        assert!(take(&mut robot, 5001, Command { halt: true, charge: false, ..from(1, 3) }));
        assert!(robot.command(5001).is_none());
        assert_eq!(robot.capacitors(5001), Capacitors::Leave, "a halt that says nothing about them");
        assert!(take(&mut robot, 5002, Command { halt: true, discharge: true, ..from(1, 4) }));
        assert_eq!(robot.capacitors(5002), Capacitors::Discharge, "it wins over the charge");
    }

    /// Prevents: a robot that is carried off the field, out of the cameras' sight, hears halts that
    /// say nothing about the capacitors for as long as it is switched on, and stays charged.
    #[test]
    fn a_robot_that_is_only_halted_does_not_stay_charged() {
        let mut robot = robot();
        assert!(take(&mut robot, 0, from(1, 1)));
        assert_eq!(robot.capacitors(0), Capacitors::Charge);
        let halt = |seq| Command { halt: true, charge: false, ..from(1, seq) };
        for tick in 1..=300 {
            let now = tick * 10;
            assert!(take(&mut robot, now, halt(1 + tick as u32)));
            let left = if now <= IDLE_TIMEOUT_MS { Capacitors::Leave } else { Capacitors::Discharge };
            assert_eq!(robot.capacitors(now), left, "{now}");
            assert!(robot.linked(now) && robot.status(now, &Status::default()).is_some());
        }
        assert!(take(&mut robot, 3010, from(1, 400)));
        assert_eq!(robot.capacitors(3010), Capacitors::Charge, "it plays again");
    }

    #[test]
    fn a_kick_is_fired_once() {
        let mut robot = robot();
        let kick = |seq, kick_id| Command { kick_id, kick_speed: 3.0, chip: false, ..from(1, seq) };
        assert!(take(&mut robot, 0, kick(1, 0)));
        assert_eq!(robot.kick(0), None, "not armed");
        assert!(take(&mut robot, 10, kick(2, 5)));
        assert_eq!(robot.kick(10), Some(Kick { chip: false, speed: 3.0 }));
        for now in 11..60 {
            assert!(take(&mut robot, now, kick(now as u32, 5)));
            assert_eq!(robot.kick(now), None, "the ball is still there, and so is the command");
        }
        assert!(take(&mut robot, 60, Command { chip: true, ..kick(60, 6) }));
        assert_eq!(robot.kick(60), Some(Kick { chip: true, speed: 3.0 }), "a new id is a new kick");
        assert_eq!(robot.status(60, &Status::default()).unwrap().kick_id, 6);

        assert!(take(&mut robot, 61, Command { halt: true, ..kick(61, 7) }));
        assert_eq!(robot.kick(61), None, "halted");
        assert!(take(&mut robot, 62, Command { kick_speed: 0.0, ..kick(62, 7) }));
        assert_eq!(robot.kick(62), None, "no speed");
        assert!(take(&mut robot, 63, kick(63, 7)));
        assert_eq!(robot.kick(164), None, "the command is too old");

        // Another program knows nothing of the ids of the one before.
        assert!(take(&mut robot, 300, Command { session: 2, ..kick(1, 6) }));
        assert!(robot.kick(300).is_some());
    }

    #[test]
    fn a_robot_reports_to_whom_it_obeys() {
        let mut robot = robot();
        let readings = Status { battery: 24.0, ball: true, ..Status::default() };
        assert_eq!(robot.status(0, &readings), None, "nobody to report to");
        assert!(take(&mut robot, 10, from(9, 70)));
        let first = robot.status(20, &readings).unwrap();
        let expected = Status {
            robot: 7,
            session: 9,
            seq: 1,
            command_seq: 70,
            battery: 24.0,
            ball: true,
            ..Status::default()
        };
        assert_eq!(first, expected);
        let late = robot.status(111, &readings).unwrap();
        assert_eq!((late.seq, late.link_lost), (2, true));
        assert!(robot.status(1010, &readings).is_some());
        assert_eq!(robot.status(1011, &readings), None, "the program is gone");
    }
}
