//! FNV-1a, 64 bits: for ids of names, layout checks and golden outputs.
//!
//! Small, usable in constants and the same everywhere. It is not a defence against chosen
//! input, and must not guard anything an attacker controls.

const PRIME: u64 = 0x0000_0100_0000_01b3;

/// A running hash. Feeding the same bytes in any number of pieces gives the same result.
#[derive(Clone, Copy, Debug)]
pub struct Fnv(u64);

impl Fnv {
    pub const fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    pub const fn write(&mut self, bytes: &[u8]) {
        // A `for` loop is not allowed in a `const fn`.
        let mut index = 0;
        while index < bytes.len() {
            self.0 = (self.0 ^ bytes[index] as u64).wrapping_mul(PRIME);
            index += 1;
        }
    }

    pub const fn finish(&self) -> u64 {
        self.0
    }
}

impl Default for Fnv {
    fn default() -> Self {
        Self::new()
    }
}

pub const fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut hash = Fnv::new();
    hash.write(bytes);
    hash.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_the_published_vectors() {
        // From the FNV reference distribution (test_fnv.c), 64-bit FNV-1a.
        for (text, expected) in [
            ("", 0xcbf2_9ce4_8422_2325),
            ("a", 0xaf63_dc4c_8601_ec8c),
            ("b", 0xaf63_df4c_8601_f1a5),
            ("foobar", 0x8594_4171_f739_67e8),
        ] {
            assert_eq!(hash_bytes(text.as_bytes()), expected, "{text:?}");
        }
    }

    #[test]
    fn pieces_and_constants_agree_with_one_call() {
        const NAME: u64 = hash_bytes(b"vision.ball");
        let mut hash = Fnv::new();
        hash.write(b"vision");
        hash.write(b"");
        hash.write(b".ball");
        assert_eq!(hash.finish(), NAME);
    }
}
