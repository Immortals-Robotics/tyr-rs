//! Messages of the newer robots.
//!
//! Every message is two ZeroMQ frames: one byte that names the type, then a proto3 message. The
//! `.proto` file is in the firmware repository, so the messages were read out of TyrSharp's
//! generated `ZmqProtocol.cs`. They are written by hand so that they are `Copy`, bounded and free of
//! allocation; the tests compare them with prost.
//!
//! The firmware also takes commands that neither code base sends (single motors, a direct kick,
//! motor enable, buzzer: topics 0, 2, 3 and 4). They are left out.

use crate::Error;
use crate::wire::{self, Value, Writer};

/// Charges or discharges the kicker capacitors (the "Mikona" board).
///
/// TyrSharp sends it before every [`RobotCommand`]: charge while playing, discharge when halted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MikonaCommand {
    pub charge: bool,
    pub discharge: bool,
    /// Neither code base sends it.
    pub clear_fault: bool,
}

/// One robot's motion, kick and dribbler for one tick.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RobotCommand {
    pub halted: bool,
    /// Field-frame velocity in m/s. Both code bases send 1.2 times the wanted speed.
    pub vx: f32,
    pub vy: f32,
    /// Degrees, counter-clockwise from field +x, as the camera sees the robot now.
    pub current_angle: f32,
    /// Degrees.
    pub target_angle: f32,
    /// The kicker the firmware calls "shoot"; 0 is no kick. Both code bases use it to **chip**, and
    /// only ever send 5 or 0. The unit is not known; TyrSharp's bench tool offers 0 to 16.
    pub shoot: f32,
    /// The kicker the firmware calls "chip"; 0 is no kick. Both code bases use it for the **flat**
    /// kick and send 0.7 times the speed in m/s. TyrSharp's bench tool offers 0 to 16.
    pub chip: f32,
    /// Surface speed. TyrSharp's bench tool labels it m/s and offers 0 to 10; the AI sends 2.
    pub dribbler_speed: f32,
    /// Newtons. TyrSharp's bench tool offers 0 to 20.
    pub dribbler_force: f32,
}

impl MikonaCommand {
    /// The first frame of the message.
    pub const TOPIC: u8 = 1;
    pub const MAX_LEN: usize = 6;

    pub fn encode(&self, out: &mut [u8]) -> usize {
        let mut w = Writer { out, len: 0 };
        put_bool(&mut w, 1, self.charge);
        put_bool(&mut w, 2, self.discharge);
        put_bool(&mut w, 3, self.clear_fault);
        w.len
    }

    pub fn decode(buf: &[u8]) -> Result<Self, Error> {
        let mut command = Self::default();
        for_each_field(buf, |number, value| match number {
            1 => command.charge.read(value),
            2 => command.discharge.read(value),
            3 => command.clear_fault.read(value),
            _ => Ok(()),
        })?;
        Ok(command)
    }
}

impl RobotCommand {
    /// The first frame of the message.
    pub const TOPIC: u8 = 5;
    pub const MAX_LEN: usize = 42;

    fn numbers(&mut self) -> [&mut f32; 8] {
        [
            &mut self.vx,
            &mut self.vy,
            &mut self.current_angle,
            &mut self.target_angle,
            &mut self.shoot,
            &mut self.chip,
            &mut self.dribbler_speed,
            &mut self.dribbler_force,
        ]
    }

    /// Sends every finite number as given, however large. The limits on `shoot` and `chip` live in
    /// `io::convert`, for both links.
    pub fn encode(&self, out: &mut [u8]) -> usize {
        let mut command = *self;
        if command.numbers().iter().any(|v| !v.is_finite()) {
            command = Self { halted: true, ..Self::default() };
        }
        let mut w = Writer { out, len: 0 };
        put_bool(&mut w, 1, command.halted);
        for (number, value) in (2..).zip(command.numbers()) {
            // proto3 leaves out a zero.
            if *value != 0.0 {
                w.key(number, 5);
                w.bytes(&value.to_le_bytes());
            }
        }
        w.len
    }

    pub fn decode(buf: &[u8]) -> Result<Self, Error> {
        let mut command = Self::default();
        for_each_field(buf, |number, value| match number {
            1 => command.halted.read(value),
            2..=9 => command.numbers()[number as usize - 2].read(value),
            _ => Ok(()),
        })?;
        if command.numbers().iter().any(|v| !v.is_finite()) {
            return Err(Error::Value("RobotCommand"));
        }
        Ok(command)
    }
}

fn put_bool(w: &mut Writer<'_>, number: u32, value: bool) {
    if value {
        w.key(number, 0);
        w.varint(1);
    }
}

fn for_each_field(
    mut buf: &[u8],
    mut read: impl FnMut(u32, Value<'_>) -> Result<(), Error>,
) -> Result<(), Error> {
    while let Some((number, value)) = wire::field(&mut buf)? {
        read(number, value)?;
    }
    Ok(())
}

/// A field of a status message.
trait Field {
    fn read(&mut self, value: Value<'_>) -> Result<(), Error>;
}

const WRONG_TYPE: Error = Error::Value("robot message field type");

impl Field for bool {
    fn read(&mut self, value: Value<'_>) -> Result<(), Error> {
        let Value::Varint(v) = value else { return Err(WRONG_TYPE) };
        *self = v != 0;
        Ok(())
    }
}

impl Field for u32 {
    fn read(&mut self, value: Value<'_>) -> Result<(), Error> {
        let Value::Varint(v) = value else { return Err(WRONG_TYPE) };
        *self = u32::try_from(v).map_err(|_| Error::Value("robot message integer"))?;
        Ok(())
    }
}

impl Field for f32 {
    fn read(&mut self, value: Value<'_>) -> Result<(), Error> {
        let Value::Fixed32(v) = value else { return Err(WRONG_TYPE) };
        *self = f32::from_bits(v);
        Ok(())
    }
}

/// How a motor is driven.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MotionMode {
    /// Also stands for a mode this code does not know.
    #[default]
    Unknown,
    Velocity,
    Position,
    Torque,
    Stopped,
}

impl Field for MotionMode {
    fn read(&mut self, value: Value<'_>) -> Result<(), Error> {
        let Value::Varint(v) = value else { return Err(WRONG_TYPE) };
        *self = match v {
            1 => MotionMode::Velocity,
            2 => MotionMode::Position,
            3 => MotionMode::Torque,
            4 => MotionMode::Stopped,
            _ => MotionMode::Unknown,
        };
        Ok(())
    }
}

/// The dribbler motor and four wheels.
pub const MAX_MOTORS: usize = 5;

/// One entry per motor. No source says which entry is which motor; the firmware numbers them
/// dribbler 0, wheels 1 to 4 when it takes a command for one.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Motors<T> {
    len: u8,
    items: [T; MAX_MOTORS],
}

impl<T> Motors<T> {
    pub fn as_slice(&self) -> &[T] {
        &self.items[..usize::from(self.len)]
    }
}

impl<T: Field> Field for Motors<T> {
    fn read(&mut self, value: Value<'_>) -> Result<(), Error> {
        let item = self.items.get_mut(usize::from(self.len)).ok_or(Error::Length("robot motors"))?;
        self.len += 1;
        item.read(value)
    }
}

/// The DIP switches, in the order sent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Switches {
    /// How many there are, at most 16.
    pub len: u8,
    /// Bit `i` is switch `i`.
    pub on: u16,
}

impl Field for Switches {
    fn read(&mut self, value: Value<'_>) -> Result<(), Error> {
        let mut push = |on: bool| {
            let bit = 1u16.checked_shl(self.len.into()).ok_or(Error::Length("robot switches"))?;
            self.on |= if on { bit } else { 0 };
            self.len += 1;
            Ok(())
        };
        match value {
            Value::Varint(v) => push(v != 0),
            // A proto3 writer packs repeated numbers into one field.
            Value::Bytes(mut packed) => {
                while !packed.is_empty() {
                    push(wire::varint(&mut packed)? != 0)?;
                }
                Ok(())
            }
            _ => Err(WRONG_TYPE),
        }
    }
}

/// A short string.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Text<const N: usize> {
    len: u8,
    bytes: [u8; N],
}

impl<const N: usize> Default for Text<N> {
    fn default() -> Self {
        Self { len: 0, bytes: [0; N] }
    }
}

impl<const N: usize> Text<N> {
    pub fn as_str(&self) -> &str {
        // `read` only stores valid UTF-8.
        std::str::from_utf8(&self.bytes[..usize::from(self.len)]).unwrap_or_default()
    }
}

impl<const N: usize> std::fmt::Debug for Text<N> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.as_str().fmt(f)
    }
}

impl<const N: usize> Field for Text<N> {
    fn read(&mut self, value: Value<'_>) -> Result<(), Error> {
        const { assert!(N <= u8::MAX as usize) };
        let Value::Bytes(bytes) = value else { return Err(WRONG_TYPE) };
        std::str::from_utf8(bytes).map_err(|_| Error::Value("robot text"))?;
        *self = Self::default();
        self.bytes.get_mut(..bytes.len()).ok_or(Error::Length("robot text"))?.copy_from_slice(bytes);
        self.len = bytes.len() as u8;
        Ok(())
    }
}

/// Declares status messages with their protobuf field numbers.
macro_rules! messages {
    ($($(#[$meta:meta])* $name:ident { $($(#[$field_meta:meta])* $number:literal $field:ident: $ty:ty,)* })*) => {$(
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, Default, PartialEq)]
        pub struct $name { $($(#[$field_meta])* pub $field: $ty,)* }

        impl Field for $name {
            fn read(&mut self, value: Value<'_>) -> Result<(), Error> {
                let Value::Bytes(buf) = value else { return Err(WRONG_TYPE) };
                for_each_field(buf, |number, value| match number {
                    $($number => self.$field.read(value),)*
                    _ => Ok(()),
                })
            }
        }
    )*};
}

messages! {
    /// Units are not recorded in either code base.
    ImuStatus {
        1 accel_x: f32,
        2 accel_y: f32,
        3 accel_z: f32,
        4 gyro_x: f32,
        5 gyro_y: f32,
        6 gyro_z: f32,
    }

    MotorState {
        /// In the unit of `mode`; which one is not recorded in either code base.
        1 target: f32,
        2 actual: f32,
        3 mode: MotionMode,
    }

    MotorStatus {
        1 enabled: bool,
        2 motors: Motors<MotorState>,
    }

    /// The 5 V and 24 V rails. Voltages are in volts; the current and energy units are not recorded
    /// in either code base.
    PowerStatus {
        1 v5_voltage: f32,
        2 v5_current: f32,
        3 v5_energy: f32,
        /// The battery.
        4 v24_voltage: f32,
        5 v24_current: f32,
        6 v24_energy: f32,
    }

    /// The kicker's charging board.
    MikonaStatus {
        1 charging: bool,
        2 discharging: bool,
        /// Charged.
        3 done: bool,
        /// Volts.
        4 voltage: f32,
        5 fault: bool,
        6 fault_invalid_cmd: bool,
        7 fault_charge_timeout: bool,
        8 fault_discharge_stuck: bool,
        /// Kicker A fired and the voltage did not fall.
        9 fault_kick_a_no_drop: bool,
        10 fault_kick_b_no_drop: bool,
    }

    RobotInfo {
        /// As the robot reports it, not limited to 0 to 15.
        1 robot_id: u32,
        2 switches: Switches,
        3 button: bool,
    }

    /// The names are the status flags of a TMC6100 gate driver.
    DriverDiag {
        1 fault_pin: bool,
        2 reset: bool,
        3 drv_otpw: bool,
        4 drv_ot: bool,
        5 uv_cp: bool,
        6 shortdet_u: bool,
        7 s2vsu: bool,
        8 shortdet_v: bool,
        9 s2gv: bool,
        10 s2vsv: bool,
        11 shortdet_w: bool,
        12 s2vsw: bool,
        13 drv_en: bool,
        14 otpw: bool,
        15 ot136c: bool,
        16 ot143c: bool,
        17 ot150c: bool,
        18 version: u32,
    }

    /// The names are the status flags of a TMC4671 motor controller.
    ControllerDiag {
        1 status_pin: bool,
        2 pid_x_target_limit: bool,
        3 pid_x_target_ddt_limit: bool,
        4 pid_x_errsum_limit: bool,
        5 pid_x_output_limit: bool,
        6 pid_v_target_limit: bool,
        7 pid_v_target_ddt_limit: bool,
        8 pid_v_errsum_limit: bool,
        9 pid_v_output_limit: bool,
        10 pid_id_target_limit: bool,
        11 pid_id_target_ddt_limit: bool,
        12 pid_id_errsum_limit: bool,
        13 pid_id_output_limit: bool,
        14 pid_iq_target_limit: bool,
        15 pid_iq_target_ddt_limit: bool,
        16 pid_iq_errsum_limit: bool,
        17 pid_iq_output_limit: bool,
        18 ipark_cirlim_u_d: bool,
        19 ipark_cirlim_u_q: bool,
        20 ipark_cirlim_u_r: bool,
        21 pwm_min: bool,
        22 pwm_max: bool,
        23 adc_i_clipped: bool,
        24 ref_sw_r: bool,
        25 ref_sw_h: bool,
        26 ref_sw_l: bool,
        27 not_pll_locked: bool,
        28 wd_error: bool,
    }

    MotorDiag {
        1 controller_ok: bool,
        2 driver_ok: bool,
        3 driver: DriverDiag,
        4 controller: ControllerDiag,
    }

    DiagStatus {
        1 imu_connected: bool,
        /// Degrees Celsius.
        2 imu_temp: f32,
        3 motors: Motors<MotorDiag>,
        4 mikona_connected: bool,
        5 mikona_fault: bool,
        /// Milliseconds one firmware loop takes, then its parts.
        6 iter_ms: f32,
        7 micro_ms: f32,
        8 imu_ms: f32,
        9 motors_ms: f32,
        10 ssid: Text<32>,
        11 hostname: Text<64>,
        12 ip: Text<46>,
    }

    /// The light barrier in front of the dribbler.
    IrSensorStatus {
        1 blocked: bool,
    }

    DribblerFeedbackStatus {
        /// Newtons.
        1 actual_force: f32,
    }
}

/// What a robot reports. Each message carries one part.
///
/// Numbers are as sent and can be NaN. A protobuf field that is absent is zero: proto3 does not
/// tell the two apart.
#[derive(Clone, Copy, Debug, PartialEq)]
// `Diag` is the big one. It is rare, and a box would cost an allocation per message.
#[allow(clippy::large_enum_variant)]
pub enum Status {
    Imu(ImuStatus),
    Motors(MotorStatus),
    Power(PowerStatus),
    Mikona(MikonaStatus),
    Info(RobotInfo),
    Diag(DiagStatus),
    IrSensor(IrSensorStatus),
    DribblerFeedback(DribblerFeedbackStatus),
}

impl Status {
    /// Decodes the two frames of a status message.
    pub fn decode(topic: &[u8], payload: &[u8]) -> Result<Self, Error> {
        fn read<T: Field + Default>(payload: &[u8]) -> Result<T, Error> {
            let mut message = T::default();
            message.read(Value::Bytes(payload))?;
            Ok(message)
        }
        let &[topic] = topic else { return Err(Error::Length("robot status topic")) };
        Ok(match topic {
            0 => Status::Imu(read(payload)?),
            1 => Status::Motors(read(payload)?),
            2 => Status::Power(read(payload)?),
            3 => Status::Mikona(read(payload)?),
            4 => Status::Info(read(payload)?),
            5 => Status::Diag(read(payload)?),
            6 => Status::IrSensor(read(payload)?),
            7 => Status::DribblerFeedback(read(payload)?),
            _ => return Err(Error::Value("robot status topic")),
        })
    }
}

#[cfg(test)]
mod tests {
    use prost::Message;

    use super::*;

    /// The messages as prost sees them, to check the codec above against. The field numbers and
    /// types are from `ZmqProtocol.cs`.
    mod reference {
        #[derive(Clone, PartialEq, prost::Message)]
        pub(super) struct Mikona {
            #[prost(bool, tag = "1")]
            pub(super) charge: bool,
            #[prost(bool, tag = "2")]
            pub(super) discharge: bool,
            #[prost(bool, tag = "3")]
            pub(super) clear_fault: bool,
        }

        #[derive(Clone, PartialEq, prost::Message)]
        pub(super) struct Robot {
            #[prost(bool, tag = "1")]
            pub(super) halted: bool,
            #[prost(float, tag = "2")]
            pub(super) vx: f32,
            #[prost(float, tag = "3")]
            pub(super) vy: f32,
            #[prost(float, tag = "4")]
            pub(super) current_angle: f32,
            #[prost(float, tag = "5")]
            pub(super) target_angle: f32,
            #[prost(float, tag = "6")]
            pub(super) shoot: f32,
            #[prost(float, tag = "7")]
            pub(super) chip: f32,
            #[prost(float, tag = "8")]
            pub(super) dribbler_speed: f32,
            #[prost(float, tag = "9")]
            pub(super) dribbler_force: f32,
        }

        #[derive(Clone, PartialEq, prost::Message)]
        pub(super) struct MotorState {
            #[prost(float, tag = "1")]
            pub(super) target: f32,
            #[prost(float, tag = "2")]
            pub(super) actual: f32,
            #[prost(int32, tag = "3")]
            pub(super) mode: i32,
        }

        #[derive(Clone, PartialEq, prost::Message)]
        pub(super) struct Motors {
            #[prost(bool, tag = "1")]
            pub(super) enabled: bool,
            #[prost(message, repeated, tag = "2")]
            pub(super) motors: Vec<MotorState>,
        }

        #[derive(Clone, PartialEq, prost::Message)]
        pub(super) struct Info {
            #[prost(uint32, tag = "1")]
            pub(super) robot_id: u32,
            #[prost(bool, repeated, tag = "2")]
            pub(super) dip: Vec<bool>,
            #[prost(bool, tag = "3")]
            pub(super) button: bool,
        }

        #[derive(Clone, PartialEq, prost::Message)]
        pub(super) struct Driver {
            #[prost(bool, tag = "17")]
            pub(super) ot150c: bool,
            #[prost(uint32, tag = "18")]
            pub(super) version: u32,
        }

        #[derive(Clone, PartialEq, prost::Message)]
        pub(super) struct Controller {
            #[prost(bool, tag = "28")]
            pub(super) wd_error: bool,
        }

        #[derive(Clone, PartialEq, prost::Message)]
        pub(super) struct MotorDiag {
            #[prost(bool, tag = "2")]
            pub(super) driver_ok: bool,
            #[prost(message, optional, tag = "3")]
            pub(super) driver: Option<Driver>,
            #[prost(message, optional, tag = "4")]
            pub(super) controller: Option<Controller>,
        }

        #[derive(Clone, PartialEq, prost::Message)]
        pub(super) struct Diag {
            #[prost(float, tag = "2")]
            pub(super) imu_temp: f32,
            #[prost(message, repeated, tag = "3")]
            pub(super) motors: Vec<MotorDiag>,
            #[prost(float, tag = "9")]
            pub(super) motors_ms: f32,
            #[prost(string, tag = "10")]
            pub(super) ssid: String,
            #[prost(string, tag = "11")]
            pub(super) hostname: String,
            #[prost(string, tag = "12")]
            pub(super) ip: String,
        }
    }

    struct Xorshift(u64);

    impl Xorshift {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        /// Zero one time in four, since proto3 treats it specially.
        fn float(&mut self) -> f32 {
            if self.next().is_multiple_of(4) { 0.0 } else { (self.next() % 20_001) as f32 / 100.0 - 100.0 }
        }
    }

    /// Bytes worked out by hand from the field numbers in `ZmqProtocol.cs`.
    #[test]
    fn command_layout() {
        let command = RobotCommand {
            halted: false,
            vx: 1.25,
            vy: 0.0,
            current_angle: 90.0,
            target_angle: -45.0,
            shoot: 0.0,
            chip: 4.5,
            dribbler_speed: 0.0,
            dribbler_force: 5.0,
        };
        let mut out = [0xaa; RobotCommand::MAX_LEN];
        let len = command.encode(&mut out);
        #[rustfmt::skip]
        let bytes = [
            0x15, 0x00, 0x00, 0xa0, 0x3f, // 2: 1.25
            0x25, 0x00, 0x00, 0xb4, 0x42, // 4: 90
            0x2d, 0x00, 0x00, 0x34, 0xc2, // 5: -45
            0x3d, 0x00, 0x00, 0x90, 0x40, // 7: 4.5
            0x4d, 0x00, 0x00, 0xa0, 0x40, // 9: 5
        ];
        assert_eq!(out[..len], bytes);
        assert_eq!(RobotCommand::decode(&bytes), Ok(command));

        let mikona = MikonaCommand { discharge: true, ..Default::default() };
        let len = mikona.encode(&mut out);
        assert_eq!(out[..len], [0x10, 1]);
        assert_eq!(MikonaCommand::decode(&out[..len]), Ok(mikona));
    }

    #[test]
    fn commands_encode_like_prost() {
        let seed = 0x5eed;
        let mut rng = Xorshift(seed);
        for i in 0..5000 {
            let n: [f32; 8] = std::array::from_fn(|_| rng.float());
            let command = RobotCommand {
                halted: rng.next().is_multiple_of(2),
                vx: n[0],
                vy: n[1],
                current_angle: n[2],
                target_angle: n[3],
                shoot: n[4],
                chip: n[5],
                dribbler_speed: n[6],
                dribbler_force: n[7],
            };
            let reference = reference::Robot {
                halted: command.halted,
                vx: n[0],
                vy: n[1],
                current_angle: n[2],
                target_angle: n[3],
                shoot: n[4],
                chip: n[5],
                dribbler_speed: n[6],
                dribbler_force: n[7],
            };
            let mut out = [0; RobotCommand::MAX_LEN];
            let len = command.encode(&mut out);
            assert_eq!(out[..len], reference.encode_to_vec(), "seed {seed:#x}, step {i}");
            assert_eq!(RobotCommand::decode(&out[..len]), Ok(command), "seed {seed:#x}, step {i}");
        }
        for bits in 0..8 {
            let [charge, discharge, clear_fault] = [1, 2, 4].map(|b| bits & b != 0);
            let command = MikonaCommand { charge, discharge, clear_fault };
            let mut out = [0; MikonaCommand::MAX_LEN];
            let len = command.encode(&mut out);
            assert_eq!(out[..len], reference::Mikona { charge, discharge, clear_fault }.encode_to_vec());
            assert_eq!(MikonaCommand::decode(&out[..len]), Ok(command));
        }
    }

    #[test]
    fn the_longest_command_fits() {
        let mut command = RobotCommand { halted: true, ..Default::default() };
        command.numbers().into_iter().for_each(|v| *v = 1.0);
        assert_eq!(command.encode(&mut [0; RobotCommand::MAX_LEN]), RobotCommand::MAX_LEN);
        let all = MikonaCommand { charge: true, discharge: true, clear_fault: true };
        assert_eq!(all.encode(&mut [0; MikonaCommand::MAX_LEN]), MikonaCommand::MAX_LEN);
    }

    #[test]
    fn a_command_that_is_not_finite_is_a_halt() {
        for bad in [f32::NAN, f32::INFINITY] {
            for i in 0..8 {
                let mut command = RobotCommand { vx: 1.0, chip: 4.0, ..Default::default() };
                *command.numbers()[i] = bad;
                let mut out = [0; RobotCommand::MAX_LEN];
                let len = command.encode(&mut out);
                assert_eq!(out[..len], [0x08, 1]);
                let sent = reference::Robot { vy: bad, ..Default::default() }.encode_to_vec();
                assert_eq!(RobotCommand::decode(&sent), Err(Error::Value("RobotCommand")));
            }
        }
    }

    #[test]
    fn status_messages_from_prost() {
        let motor = |i: u8| reference::MotorState { target: i.into(), actual: -1.5, mode: i.into() };
        let sent = reference::Motors { enabled: true, motors: (0..5).map(motor).collect() };
        let Ok(Status::Motors(status)) = Status::decode(&[1], &sent.encode_to_vec()) else { panic!() };
        assert!(status.enabled);
        assert_eq!(status.motors.as_slice().len(), 5);
        assert_eq!(
            status.motors.as_slice()[3],
            MotorState { target: 3.0, actual: -1.5, mode: MotionMode::Torque }
        );

        let sent = reference::Motors { enabled: false, motors: (0..6).map(motor).collect() };
        assert_eq!(Status::decode(&[1], &sent.encode_to_vec()), Err(Error::Length("robot motors")));

        let mut sent = reference::Info { robot_id: 300, dip: vec![true, false, false, true], button: true };
        let info = RobotInfo { robot_id: 300, switches: Switches { len: 4, on: 0b1001 }, button: true };
        assert_eq!(Status::decode(&[4], &sent.encode_to_vec()), Ok(Status::Info(info)));
        // The same switches in one packed field.
        let packed = [0x08, 0xac, 0x02, 0x12, 4, 1, 0, 0, 1, 0x18, 1];
        assert_eq!(Status::decode(&[4], &packed), Ok(Status::Info(info)));
        sent.dip = vec![true; 17];
        assert_eq!(Status::decode(&[4], &sent.encode_to_vec()), Err(Error::Length("robot switches")));

        let sent = reference::Diag {
            imu_temp: 41.5,
            motors: vec![reference::MotorDiag {
                driver_ok: true,
                driver: Some(reference::Driver { ot150c: true, version: 16 }),
                controller: Some(reference::Controller { wd_error: true }),
            }],
            motors_ms: 0.25,
            ssid: "x".repeat(32),
            hostname: "robot-5".into(),
            ip: "192.168.188.5".into(),
        };
        let Ok(Status::Diag(diag)) = Status::decode(&[5], &sent.encode_to_vec()) else { panic!() };
        assert_eq!((diag.imu_temp, diag.motors_ms), (41.5, 0.25));
        assert_eq!(diag.ssid.as_str(), sent.ssid);
        assert_eq!((diag.hostname.as_str(), diag.ip.as_str()), ("robot-5", "192.168.188.5"));
        let [motor] = diag.motors.as_slice() else { panic!() };
        assert!(motor.driver_ok && !motor.controller_ok);
        assert!(motor.driver.ot150c && motor.controller.wd_error && !motor.controller.status_pin);
        assert_eq!(motor.driver.version, 16);

        let long = reference::Diag { ssid: "x".repeat(33), ..Default::default() };
        assert_eq!(Status::decode(&[5], &long.encode_to_vec()), Err(Error::Length("robot text")));
    }

    #[test]
    fn status_rejects_bad_input() {
        assert_eq!(Status::decode(&[], &[]), Err(Error::Length("robot status topic")));
        assert_eq!(Status::decode(&[0, 0], &[]), Err(Error::Length("robot status topic")));
        assert_eq!(Status::decode(&[8], &[]), Err(Error::Value("robot status topic")));
        // Field 1 of an IR status as a float instead of a bool, then cut short.
        assert_eq!(Status::decode(&[6], &[0x0d, 0, 0, 0, 0]), Err(WRONG_TYPE));
        assert!(Status::decode(&[6], &[0x08]).is_err());
        // A field from newer firmware is skipped.
        let newer = Status::decode(&[6], &[0x08, 1, 0x7a, 1, 0]);
        assert_eq!(newer, Ok(Status::IrSensor(IrSensorStatus { blocked: true })));
        // A motion mode from newer firmware does not cost the message.
        let Ok(Status::Motors(m)) = Status::decode(&[1], &[0x12, 2, 0x18, 9]) else { panic!() };
        assert_eq!(m.motors.as_slice()[0].mode, MotionMode::Unknown);
    }

    #[test]
    fn random_bytes_never_panic() {
        let seed = 0xf00d;
        let mut rng = Xorshift(seed);
        let mut buf = [0u8; 48];
        for _ in 0..200_000 {
            // Small bytes are more often valid keys and lengths, and get further.
            let mask = if rng.next().is_multiple_of(2) { 0xff } else { 0x1f };
            buf.iter_mut().for_each(|b| *b = rng.next() as u8 & mask);
            let len = (rng.next() % 49) as usize;
            let buf = &buf[..len];
            for topic in 0..9 {
                let _ = Status::decode(&[topic], buf);
            }
            let _ = RobotCommand::decode(buf);
            let _ = MikonaCommand::decode(buf);
            let _ = crate::robot::nrf::Frame::decode(buf);
            let _ = crate::robot::Beacon::decode(buf);
        }
    }
}
