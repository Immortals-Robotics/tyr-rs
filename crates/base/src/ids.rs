//! Teams and robots.

use core::fmt;

/// The most robots one team can field, and the size of every per-robot array.
pub const MAX_ROBOTS: usize = 16;

/// A team by shirt colour. There is no "unknown": a value that may be absent is an `Option`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
#[repr(u8)]
pub enum TeamColor {
    #[default]
    Yellow = 0,
    Blue = 1,
}

impl TeamColor {
    pub const BOTH: [Self; 2] = [Self::Yellow, Self::Blue];

    pub const fn opposite(self) -> Self {
        match self {
            Self::Yellow => Self::Blue,
            Self::Blue => Self::Yellow,
        }
    }

    /// 0 for yellow, 1 for blue: the index into a per-team pair.
    pub const fn index(self) -> usize {
        self as usize
    }
}

impl fmt::Display for TeamColor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Yellow => "yellow",
            Self::Blue => "blue",
        })
    }
}

/// A robot's pattern id within its team, always below [`MAX_ROBOTS`].
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[repr(transparent)]
pub struct RobotId(u8);

impl RobotId {
    /// `None` when `id` is not a valid pattern id, which wire data can be.
    pub const fn new(id: u32) -> Option<Self> {
        if (id as usize) < MAX_ROBOTS { Some(Self(id as u8)) } else { None }
    }

    /// For loops over every slot. Panics when `index >= MAX_ROBOTS`.
    pub const fn from_index(index: usize) -> Self {
        assert!(index < MAX_ROBOTS);
        Self(index as u8)
    }

    pub const fn index(self) -> usize {
        self.0 as usize
    }

    pub const fn get(self) -> u8 {
        self.0
    }

    /// Every id in ascending order.
    pub fn all() -> impl Iterator<Item = Self> {
        (0..MAX_ROBOTS as u8).map(Self)
    }
}

impl fmt::Display for RobotId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}
impl fmt::Debug for RobotId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{}", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn robot_id_rejects_out_of_range() {
        assert_eq!(RobotId::new(15).map(RobotId::index), Some(15));
        assert_eq!(RobotId::new(16), None);
        assert_eq!(RobotId::new(u32::MAX), None);
        assert_eq!(RobotId::all().count(), MAX_ROBOTS);
    }

    #[test]
    fn team_color() {
        assert_eq!(TeamColor::Yellow.opposite(), TeamColor::Blue);
        assert_eq!(TeamColor::Blue.index(), 1);
    }
}
