//! The protobuf wire format: just enough to scan a message without allocating.

use crate::Error;

const MALFORMED: Error = Error::Length("protobuf field");

/// The payload of one field, by wire type.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Value<'a> {
    Varint(u64),
    Fixed64,
    Fixed32(u32),
    Bytes(&'a [u8]),
}

/// Takes one varint off the front of `buf`.
pub(crate) fn varint(buf: &mut &[u8]) -> Result<u64, Error> {
    let mut value = 0;
    for shift in (0..64).step_by(7) {
        let (&byte, rest) = buf.split_first().ok_or(MALFORMED)?;
        *buf = rest;
        value |= u64::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return Ok(value);
        }
    }
    Err(MALFORMED)
}

fn take<'a>(buf: &mut &'a [u8], len: usize) -> Result<&'a [u8], Error> {
    let (head, rest) = buf.split_at_checked(len).ok_or(MALFORMED)?;
    *buf = rest;
    Ok(head)
}

/// Takes the next field number and value off the front of `buf`, or `None` at the end.
pub(crate) fn field<'a>(buf: &mut &'a [u8]) -> Result<Option<(u32, Value<'a>)>, Error> {
    if buf.is_empty() {
        return Ok(None);
    }
    let key = varint(buf)?;
    let number =
        u32::try_from(key >> 3).ok().filter(|&n| n != 0).ok_or(Error::Value("protobuf field number"))?;
    let value = match key & 7 {
        0 => Value::Varint(varint(buf)?),
        1 => take(buf, 8).map(|_| Value::Fixed64)?,
        2 => {
            let len = usize::try_from(varint(buf)?).map_err(|_| MALFORMED)?;
            Value::Bytes(take(buf, len)?)
        }
        5 => {
            let bytes = take(buf, 4)?;
            Value::Fixed32(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
        }
        _ => return Err(Error::Value("protobuf wire type")),
    };
    Ok(Some((number, value)))
}

/// Appends to a caller's buffer. Panics when the buffer is too short.
pub(crate) struct Writer<'a> {
    pub(crate) out: &'a mut [u8],
    pub(crate) len: usize,
}

impl Writer<'_> {
    pub(crate) fn bytes(&mut self, bytes: &[u8]) {
        self.out[self.len..self.len + bytes.len()].copy_from_slice(bytes);
        self.len += bytes.len();
    }

    pub(crate) fn varint(&mut self, mut value: u64) {
        while value >= 0x80 {
            self.bytes(&[value as u8 | 0x80]);
            value >>= 7;
        }
        self.bytes(&[value as u8]);
    }

    pub(crate) fn key(&mut self, number: u32, wire_type: u32) {
        self.varint(u64::from(number << 3 | wire_type));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varints_round_trip_and_stop_at_ten_bytes() {
        for value in [0, 1, 127, 128, 300, u64::from(u32::MAX), u64::MAX] {
            let mut out = [0; 10];
            let mut w = Writer { out: &mut out, len: 0 };
            w.varint(value);
            let len = w.len;
            assert_eq!(varint(&mut &out[..len]), Ok(value));
            assert!(varint(&mut &out[..len - 1]).is_err());
        }
        assert!(varint(&mut &[0x80; 11][..]).is_err());
    }

    #[test]
    fn a_length_past_the_end_is_an_error() {
        assert!(field(&mut &[0x0a, 5, 1, 2][..]).is_err());
        // Length u64::MAX must not overflow.
        assert!(field(&mut &[0x0a, 255, 255, 255, 255, 255, 255, 255, 255, 255, 1][..]).is_err());
        assert!(field(&mut &[0x0b][..]).is_err(), "groups are not supported");
        assert!(field(&mut &[0x00, 0][..]).is_err(), "field number zero");
    }
}
