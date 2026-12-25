//! Radio frames for the older robots.
//!
//! A datagram is one [`Frame::Move`] or [`Frame::Halt`] per robot followed by one
//! [`Frame::Heartbeat`], back to back. Every frame starts with an address, its own length and a
//! command number.

use super::{MAX_ROBOTS, robot_id};
use crate::Error;

/// The longest datagram: a move for every robot and the heartbeat.
pub const MAX_DATAGRAM: usize = MAX_ROBOTS * Frame::MAX_LEN + SHORT_LEN;

const MOVE_LEN: usize = 15;
const SHORT_LEN: usize = 10;
const MOVE: u8 = 12;
const HALT: u8 = 6;
/// The address no robot has, which the base station takes the heartbeat on.
const HEARTBEAT_ADDRESS: u8 = 25;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Frame {
    /// 15 bytes, command 12.
    Move(Move),
    /// 10 bytes, command 6, the rest zero.
    Halt { robot: u8 },
    /// 10 bytes to address 25, the rest zero.
    Heartbeat,
}

/// | Bytes | Content |
/// |---|---|
/// | 0 | robot id, 0 to 15 |
/// | 1 | 15, the frame length |
/// | 2 | 12, the command |
/// | 3..5 | `vx` |
/// | 5..7 | `vy` |
/// | 7..9 | `target_angle` |
/// | 9..11 | `current_angle` |
/// | 11 | `kick` |
/// | 12 | `chip` |
/// | 13..15 | zero |
///
/// The numbers are IEEE 754 half precision, little-endian: 11 significant bits, so 180° is sent to
/// the nearest 0.125°, and magnitudes from 65520 up do not fit.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Move {
    pub robot: u8,
    /// Field-frame velocity in units of 22 mm/s. The robot turns it into its own frame with
    /// `current_angle`. C++ Tyr calls the 22 a magic number to verify; TyrSharp copied it.
    pub vx: f32,
    pub vy: f32,
    /// Degrees, counter-clockwise from field +x.
    pub target_angle: f32,
    /// Degrees, as the camera sees the robot now.
    pub current_angle: f32,
    /// Flat kick strength, 0 to 100, after the per-robot calibration. 0 is no kick. TyrSharp
    /// computes `a * speed + b` with the speed in m/s and drops the fraction.
    pub kick: u8,
    /// Chip strength, 0 to 100, after the per-robot calibration. 0 is no chip. TyrSharp computes
    /// `a * power + b` with a power from 0 to 150 that is not a speed. The caller sets at most
    /// one of `kick` and `chip`; the encoder does not check.
    pub chip: u8,
}

impl Frame {
    pub const MAX_LEN: usize = MOVE_LEN;

    /// The number of bytes a decoded frame took: where the next one starts in a datagram. A move
    /// that [`encode`](Self::encode) turns into a halt is shorter than this says.
    pub fn wire_len(&self) -> usize {
        if let Frame::Move(_) = self { MOVE_LEN } else { SHORT_LEN }
    }

    /// Panics when the robot id is above 15: 25 would be the heartbeat address.
    ///
    /// The limits on kick and chip live in `io::convert`, for both links. Here they are only kept
    /// within the 100 that the format allows. A motion is sent as given if it fits.
    pub fn encode(&self, out: &mut [u8]) -> usize {
        let short = |out: &mut [u8], address, command| {
            out[..SHORT_LEN].fill(0);
            out[..3].copy_from_slice(&[address, SHORT_LEN as u8, command]);
            SHORT_LEN
        };
        let checked = |robot| robot_id(robot).expect("robot ids come from arrays of 16");
        match *self {
            Frame::Heartbeat => short(out, HEARTBEAT_ADDRESS, 0),
            Frame::Halt { robot } => short(out, checked(robot), HALT),
            Frame::Move(m) => {
                let numbers = [m.vx, m.vy, m.target_angle, m.current_angle].map(half_from_f32);
                if numbers.iter().any(|&h| !f32_from_half(h).is_finite()) {
                    return short(out, checked(m.robot), HALT);
                }
                let out = &mut out[..MOVE_LEN];
                out[..3].copy_from_slice(&[checked(m.robot), MOVE_LEN as u8, MOVE]);
                for (bytes, half) in out[3..11].as_chunks_mut().0.iter_mut().zip(numbers) {
                    *bytes = half.to_le_bytes();
                }
                out[11..].copy_from_slice(&[m.kick.min(100), m.chip.min(100), 0, 0]);
                MOVE_LEN
            }
        }
    }

    /// Reads the frame at the front of `buf`; the next one starts [`wire_len`](Self::wire_len)
    /// bytes on. Bytes the protocol leaves at zero must be zero.
    pub fn decode(buf: &[u8]) -> Result<Self, Error> {
        let &[address, len, command, ..] = buf else { return Err(Error::Length("radio frame")) };
        let frame = buf.get(..usize::from(len)).ok_or(Error::Length("radio frame"))?;
        let (expected, zeros) = match (address, command) {
            (HEARTBEAT_ADDRESS, 0) | (_, HALT) => (SHORT_LEN, 3),
            (_, MOVE) => (MOVE_LEN, 13),
            _ => return Err(Error::Value("radio command")),
        };
        if frame.len() != expected {
            return Err(Error::Length("radio frame"));
        }
        if frame[zeros..].iter().any(|&b| b != 0) {
            return Err(Error::Value("radio reserved bytes"));
        }
        if (address, command) == (HEARTBEAT_ADDRESS, 0) {
            return Ok(Frame::Heartbeat);
        }
        let robot = robot_id(address)?;
        if command == HALT {
            return Ok(Frame::Halt { robot });
        }
        let number = |at: usize| f32_from_half(u16::from_le_bytes([frame[at], frame[at + 1]]));
        let m = Move {
            robot,
            vx: number(3),
            vy: number(5),
            target_angle: number(7),
            current_angle: number(9),
            kick: frame[11],
            chip: frame[12],
        };
        if ![m.vx, m.vy, m.target_angle, m.current_angle].iter().all(|v| v.is_finite()) {
            return Err(Error::Value("radio motion"));
        }
        if m.kick > 100 || m.chip > 100 {
            return Err(Error::Value("radio kick"));
        }
        Ok(Frame::Move(m))
    }
}

/// 2^-24, the smallest half-precision number.
const HALF_STEP: f32 = 1.0 / 16_777_216.0;

/// Rounds to the nearest half-precision number, ties to even. (`f16` is not stable yet.)
fn half_from_f32(value: f32) -> u16 {
    let sign = (value.to_bits() >> 16) as u16 & 0x8000;
    let bits = value.to_bits() & 0x7fff_ffff;
    sign | if bits > 0x7f80_0000 {
        0x7e00
    } else if bits >= 0x4780_0000 {
        0x7c00
    } else if bits < 0x3880_0000 {
        // Below 2^-14 the result is a multiple of 2^-24. Rounding up to 1024 gives 2^-14.
        (f32::from_bits(bits) / HALF_STEP).round_ties_even() as u16
    } else {
        // Change the exponent bias from 127 to 15 and drop 13 mantissa bits. A carry out of the
        // mantissa goes to the exponent, which is what rounding up to a power of two needs.
        let bits = bits - (112 << 23);
        ((bits + 0x0fff + (bits >> 13 & 1)) >> 13) as u16
    }
}

fn f32_from_half(half: u16) -> f32 {
    let (exponent, mantissa) = (u32::from(half >> 10 & 0x1f), u32::from(half & 0x3ff));
    let magnitude = match exponent {
        0 => mantissa as f32 * HALF_STEP,
        31 => f32::from_bits(0x7f80_0000 | mantissa << 13),
        _ => f32::from_bits((exponent + 112) << 23 | mantissa << 13),
    };
    if half & 0x8000 != 0 { -magnitude } else { magnitude }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encoded(frame: Frame) -> Vec<u8> {
        // Not zero, so a byte the encoder leaves out shows.
        let mut out = [0xaa; Frame::MAX_LEN];
        let len = frame.encode(&mut out);
        out[..len].to_vec()
    }

    /// Worked out by hand from `Nrf.cs` for motion (2200, -550) mm/s, target 90°, current -45°.
    #[test]
    fn move_layout() {
        let m = Move {
            robot: 4,
            vx: 100.0,
            vy: -25.0,
            target_angle: 90.0,
            current_angle: -45.0,
            kick: 71,
            chip: 0,
        };
        let bytes = [4, 15, 12, 0x40, 0x56, 0x40, 0xce, 0xa0, 0x55, 0xa0, 0xd1, 71, 0, 0, 0];
        assert_eq!(encoded(Frame::Move(m)), bytes);
        assert_eq!(Frame::decode(&bytes), Ok(Frame::Move(m)));

        let chip = Move { kick: 0, chip: 38, ..m };
        assert_eq!(encoded(Frame::Move(chip))[11..], [0, 38, 0, 0]);
    }

    #[test]
    fn halt_and_heartbeat_layout() {
        assert_eq!(encoded(Frame::Halt { robot: 3 }), [3, 10, 6, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(encoded(Frame::Heartbeat), [25, 10, 0, 0, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn a_motion_that_cannot_be_sent_is_a_halt() {
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 65520.0, 1e30] {
            for i in 0..4 {
                let mut n = [0.0; 4];
                n[i] = bad;
                let [vx, vy, target_angle, current_angle] = n;
                let m = Move { robot: 9, vx, vy, target_angle, current_angle, kick: 50, chip: 0 };
                assert_eq!(encoded(Frame::Move(m)), encoded(Frame::Halt { robot: 9 }));
            }
        }
    }

    #[test]
    fn a_full_datagram_splits_back_into_its_frames() {
        let mut frames: Vec<_> = (0..16)
            .map(|robot| match robot % 3 {
                0 => Frame::Halt { robot },
                _ => Frame::Move(Move { robot, vx: f32::from(robot), kick: 100, ..Move::default() }),
            })
            .collect();
        frames.push(Frame::Heartbeat);
        let mut out = [0; MAX_DATAGRAM];
        let mut len = 0;
        for frame in &frames {
            len += frame.encode(&mut out[len..]);
        }
        let mut rest = &out[..len];
        for frame in &frames {
            assert_eq!(Frame::decode(rest), Ok(*frame));
            rest = &rest[frame.wire_len()..];
        }
        assert!(rest.is_empty());
    }

    #[test]
    fn decode_rejects_bad_frames() {
        let good = encoded(Frame::Move(Move::default()));
        for len in 0..good.len() {
            assert_eq!(Frame::decode(&good[..len]), Err(Error::Length("radio frame")));
        }
        let with = |changes: &[(usize, u8)]| {
            let mut bytes = good.clone();
            bytes.push(0);
            changes.iter().for_each(|&(at, value)| bytes[at] = value);
            Frame::decode(&bytes)
        };
        assert!(with(&[]).is_ok());
        assert_eq!(with(&[(1, 14)]), Err(Error::Length("radio frame")));
        assert_eq!(with(&[(1, 16)]), Err(Error::Length("radio frame")));
        assert_eq!(with(&[(2, 13)]), Err(Error::Value("radio command")));
        assert_eq!(with(&[(0, 16)]), Err(Error::Value("robot id")));
        assert_eq!(with(&[(0, 25)]), Err(Error::Value("robot id")));
        assert_eq!(with(&[(4, 0x7c)]), Err(Error::Value("radio motion")));
        assert_eq!(with(&[(11, 101)]), Err(Error::Value("radio kick")));
        assert_eq!(with(&[(12, 101)]), Err(Error::Value("radio kick")));
        assert_eq!(with(&[(14, 1)]), Err(Error::Value("radio reserved bytes")));
    }

    #[test]
    fn half_precision() {
        for (value, half) in [
            (0.0, 0),
            (-0.0, 0x8000),
            (1.0, 0x3c00),
            (-2.0, 0xc000),
            (65504.0, 0x7bff),
            (65519.996, 0x7bff),
            (65520.0, 0x7c00),
            (6.103_515_6e-5, 0x0400),
            (5.960_464_5e-8, 0x0001),
            (2.980_232_2e-8, 0x0000),
            (f32::MIN_POSITIVE, 0x0000),
        ] {
            assert_eq!(half_from_f32(value), half, "{value}");
        }
        assert!(f32_from_half(half_from_f32(f32::NAN)).is_nan());

        // Every finite half survives, and so does everything nearer to it than to its neighbour.
        for half in 0..0x7bffu16 {
            let (low, high) = (f32_from_half(half), f32_from_half(half + 1));
            let middle = (low + high) / 2.0;
            assert_eq!(half_from_f32(low), half);
            assert_eq!(half_from_f32(-low), half | 0x8000);
            assert_eq!(half_from_f32(middle.next_down()), half);
            assert_eq!(half_from_f32(middle), half + (half & 1), "tie goes to even");
            assert_eq!(half_from_f32(middle.next_up()), half + 1);
        }
    }
}
