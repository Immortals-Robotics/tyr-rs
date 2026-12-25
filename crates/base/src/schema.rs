//! Fixed-layout encoding with a description of itself.
//!
//! A [`Record`] type has one encoding: little-endian, fixed size, no padding, every byte
//! defined. The recording stores these bytes with the type's [`TypeDesc`], so a viewer
//! decodes them without the Rust type and an old recording stays readable. The same bytes
//! feed golden hashes.
//!
//! There are two hashes of a type. [`layout_hash`] covers the encoding and nothing else, so
//! it is the same on every platform: recordings compare it. [`state_hash`] adds the size and
//! alignment in memory: hot reload compares it, because it keeps the state where it is and
//! hands it to code from another build.
//!
//! Derive it: `#[derive(Record)]` works on structs with named fields and on enums, and
//! needs every field to be a `Record`.

use glam::{DVec2, DVec3, Vec2, Vec3};

use crate::angle::Angle;
use crate::containers::{FixedStr, FixedVec, Ring, RobotArray};
use crate::hash::Fnv;
use crate::ids::{MAX_ROBOTS, RobotId, TeamColor};
use crate::time::{Duration, Timestamp};

/// There is no impl for references, `&'static str`, function pointers or trait objects. That
/// is what keeps pointers into a library out of the state that survives its reload:
///
/// ```compile_fail,E0277
/// #[derive(base::Record)]
/// struct State {
///     name: &'static str,
/// }
/// ```
/// ```compile_fail,E0277
/// #[derive(base::Record)]
/// struct State {
///     skill: fn(u32) -> u32,
/// }
/// ```
pub trait Record: Sized {
    /// Encoded size in bytes, the same for every value.
    const SIZE: usize;
    const DESC: &'static TypeDesc;
    /// A hash of the size and alignment in memory. The derive folds in the `MEM` of every
    /// field, and the containers here that of their element.
    const MEM: u64 = mem_of::<Self>();

    /// Writes the value into `out`, which must be exactly [`Self::SIZE`] bytes.
    fn write(&self, out: &mut [u8]);

    /// Reads a value from exactly [`Self::SIZE`] bytes. `None` when they are not an encoding
    /// of this type: an unknown enum tag, a length past capacity, text that is not UTF-8.
    fn read(bytes: &[u8]) -> Option<Self>;
}

#[derive(Debug, PartialEq)]
pub struct TypeDesc {
    pub name: &'static str,
    pub size: usize,
    pub kind: Kind,
}

/// The bytes of a type as written. Where a variant says that the rest is zero, writers write
/// zeros and readers do not check.
#[derive(Debug, PartialEq)]
pub enum Kind {
    /// One byte, 0 or 1.
    Bool,
    U8,
    U16,
    U32,
    U64,
    I8,
    I16,
    I32,
    I64,
    F32,
    F64,
    /// Fields at fixed offsets.
    Struct(&'static [FieldDesc]),
    /// A `u8` tag at offset 0, then the fields of that variant; the rest is zero.
    Enum(&'static [VariantDesc]),
    /// `len` elements back to back.
    Array {
        elem: &'static TypeDesc,
        len: usize,
    },
    /// A `u32` count, then `cap` element slots; slots past the count are zero.
    Vec {
        elem: &'static TypeDesc,
        cap: usize,
    },
    /// A `u16` byte count, then `cap` bytes of UTF-8; bytes past the count are zero.
    Str {
        cap: usize,
    },
    /// A `u8` that is 0 or 1, then the value; zero when absent.
    Option(&'static TypeDesc),
}

#[derive(Debug, PartialEq)]
pub struct FieldDesc {
    pub name: &'static str,
    pub offset: usize,
    pub ty: &'static TypeDesc,
}

#[derive(Debug, PartialEq)]
pub struct VariantDesc {
    pub name: &'static str,
    pub tag: u8,
    /// Offsets count from the start of the enum, so the first field is at 1.
    pub fields: &'static [FieldDesc],
}

/// A hash of everything that decides how bytes map to fields: names, kinds, sizes, offsets.
/// Equal hashes mean bytes written by one build are read correctly by the other. It says
/// nothing about the layout in memory; see [`state_hash`].
pub fn layout_hash(desc: &TypeDesc) -> u64 {
    fn fields(hash: &mut Fnv, list: &[FieldDesc]) {
        hash.write(&(list.len() as u64).to_le_bytes());
        for field in list {
            hash.write(field.name.as_bytes());
            hash.write(&(field.offset as u64).to_le_bytes());
            walk(hash, field.ty);
        }
    }
    fn walk(hash: &mut Fnv, desc: &TypeDesc) {
        hash.write(desc.name.as_bytes());
        hash.write(&(desc.size as u64).to_le_bytes());
        let (tag, count): (u8, usize) = match &desc.kind {
            Kind::Bool => (0, 0),
            Kind::U8 => (1, 0),
            Kind::U16 => (2, 0),
            Kind::U32 => (3, 0),
            Kind::U64 => (4, 0),
            Kind::I8 => (5, 0),
            Kind::I16 => (6, 0),
            Kind::I32 => (7, 0),
            Kind::I64 => (8, 0),
            Kind::F32 => (9, 0),
            Kind::F64 => (10, 0),
            Kind::Struct(_) => (11, 0),
            Kind::Enum(variants) => (12, variants.len()),
            Kind::Array { len, .. } => (13, *len),
            Kind::Vec { cap, .. } => (14, *cap),
            Kind::Str { cap } => (15, *cap),
            Kind::Option(_) => (16, 0),
        };
        hash.write(&[tag]);
        hash.write(&(count as u64).to_le_bytes());
        match &desc.kind {
            Kind::Struct(list) => fields(hash, list),
            Kind::Enum(variants) => {
                for variant in *variants {
                    hash.write(variant.name.as_bytes());
                    hash.write(&[variant.tag]);
                    fields(hash, variant.fields);
                }
            }
            Kind::Array { elem, .. } | Kind::Vec { elem, .. } | Kind::Option(elem) => walk(hash, elem),
            _ => {}
        }
    }
    let mut hash = Fnv::new();
    walk(&mut hash, desc);
    hash.finish()
}

/// The size and alignment of `T` in memory, hashed.
pub const fn mem_of<T>() -> u64 {
    let mut hash = Fnv::new();
    hash.write(&(size_of::<T>() as u64).to_le_bytes());
    hash.write(&(align_of::<T>() as u64).to_le_bytes());
    hash.finish()
}

/// The `MEM` of a container of `T`. A change inside `T` can leave every size around it alone.
const fn mem_around<Container, T: Record>() -> u64 {
    let mut hash = Fnv::new();
    hash.write(&mem_of::<Container>().to_le_bytes());
    hash.write(&T::MEM.to_le_bytes());
    hash.finish()
}

/// Whether a value of `T` in memory can be used by code from another build: [`layout_hash`]
/// and [`Record::MEM`] together.
///
/// It does not see the order of fields in memory. A `repr(C)` type that derives [`Record`] has the
/// order of its description. What implements it by hand, as the containers do, may not: `hot`
/// compares their source. For any other type, `Option` among them, the compiler chooses, and makes the
/// same choice for the same source: the host and the library must come from one compiler.
pub fn state_hash<T: Record>() -> u64 {
    let mut hash = Fnv::new();
    hash.write(&layout_hash(T::DESC).to_le_bytes());
    hash.write(&T::MEM.to_le_bytes());
    hash.finish()
}

macro_rules! number {
    ($($ty:ident => $kind:ident),* $(,)?) => {$(
        impl Record for $ty {
            const SIZE: usize = size_of::<$ty>();
            const DESC: &'static TypeDesc =
                &TypeDesc { name: stringify!($ty), size: size_of::<$ty>(), kind: Kind::$kind };
            #[inline]
            fn write(&self, out: &mut [u8]) {
                out.copy_from_slice(&self.to_le_bytes());
            }
            #[inline]
            fn read(bytes: &[u8]) -> Option<Self> {
                Some($ty::from_le_bytes(bytes.try_into().ok()?))
            }
        }
    )*};
}
number!(u8 => U8, u16 => U16, u32 => U32, u64 => U64, i8 => I8, i16 => I16, i32 => I32, i64 => I64);
number!(f32 => F32, f64 => F64);

impl Record for bool {
    const SIZE: usize = 1;
    const DESC: &'static TypeDesc = &TypeDesc { name: "bool", size: 1, kind: Kind::Bool };
    #[inline]
    fn write(&self, out: &mut [u8]) {
        out.copy_from_slice(&[*self as u8]);
    }
    #[inline]
    fn read(bytes: &[u8]) -> Option<Self> {
        match bytes {
            [0] => Some(false),
            [1] => Some(true),
            _ => None,
        }
    }
}

/// The slot of element `index` in a run of `T`.
#[inline]
fn slot<T: Record>(index: usize) -> core::ops::Range<usize> {
    index * T::SIZE..(index + 1) * T::SIZE
}

impl<T: Record, const N: usize> Record for [T; N] {
    const SIZE: usize = T::SIZE * N;
    const MEM: u64 = mem_around::<Self, T>();
    const DESC: &'static TypeDesc =
        &TypeDesc { name: "array", size: T::SIZE * N, kind: Kind::Array { elem: T::DESC, len: N } };
    fn write(&self, out: &mut [u8]) {
        assert_eq!(out.len(), Self::SIZE);
        for (index, item) in self.iter().enumerate() {
            item.write(&mut out[slot::<T>(index)]);
        }
    }
    fn read(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::SIZE {
            return None;
        }
        let mut valid = true;
        let items: [Option<T>; N] = core::array::from_fn(|index| {
            let item = T::read(&bytes[slot::<T>(index)]);
            valid &= item.is_some();
            item
        });
        // `valid` says every slot is `Some`, so the `None` arm is never taken.
        valid.then(|| items.map(|item| item.unwrap_or_else(|| unreachable!())))
    }
}

impl<T: Record> Record for Option<T> {
    const SIZE: usize = 1 + T::SIZE;
    const MEM: u64 = mem_around::<Self, T>();
    const DESC: &'static TypeDesc =
        &TypeDesc { name: "Option", size: 1 + T::SIZE, kind: Kind::Option(T::DESC) };
    fn write(&self, out: &mut [u8]) {
        assert_eq!(out.len(), Self::SIZE);
        match self {
            Some(value) => {
                out[0] = 1;
                value.write(&mut out[1..]);
            }
            None => out.fill(0),
        }
    }
    fn read(bytes: &[u8]) -> Option<Self> {
        match bytes.split_first()? {
            (0, rest) if rest.len() == T::SIZE => Some(None),
            (1, rest) => T::read(rest).map(Some),
            _ => None,
        }
    }
}

/// A count, then the items in order. A ring is written oldest first, so equal contents give
/// equal bytes whatever the history.
macro_rules! counted {
    ($ty:ident) => {
        impl<T: Record + Copy + Default, const N: usize> Record for $ty<T, N> {
            const SIZE: usize = 4 + T::SIZE * N;
            const MEM: u64 = mem_around::<Self, T>();
            const DESC: &'static TypeDesc = &TypeDesc {
                name: stringify!($ty),
                size: 4 + T::SIZE * N,
                kind: Kind::Vec { elem: T::DESC, cap: N },
            };
            fn write(&self, out: &mut [u8]) {
                assert_eq!(out.len(), Self::SIZE);
                let (count, slots) = out.split_at_mut(4);
                count.copy_from_slice(&(self.len() as u32).to_le_bytes());
                for (index, item) in self.iter().enumerate() {
                    item.write(&mut slots[slot::<T>(index)]);
                }
                slots[self.len() * T::SIZE..].fill(0);
            }
            fn read(bytes: &[u8]) -> Option<Self> {
                if bytes.len() != Self::SIZE {
                    return None;
                }
                let (count, slots) = bytes.split_at(4);
                let count = u32::read(count)? as usize;
                if count > N {
                    return None;
                }
                let mut out = Self::new();
                for index in 0..count {
                    // Cannot be full: `count` was checked.
                    let _ = out.push(T::read(&slots[slot::<T>(index)])?);
                }
                Some(out)
            }
        }
    };
}
counted!(FixedVec);
counted!(Ring);

impl<const N: usize> Record for FixedStr<N> {
    const SIZE: usize = 2 + N;
    const DESC: &'static TypeDesc = &TypeDesc { name: "FixedStr", size: 2 + N, kind: Kind::Str { cap: N } };
    fn write(&self, out: &mut [u8]) {
        assert_eq!(out.len(), Self::SIZE);
        let (count, text) = out.split_at_mut(2);
        count.copy_from_slice(&(self.len() as u16).to_le_bytes());
        text[..self.len()].copy_from_slice(self.as_bytes());
        text[self.len()..].fill(0);
    }
    fn read(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::SIZE {
            return None;
        }
        let (count, text) = bytes.split_at(2);
        let count = u16::read(count)? as usize;
        let text = core::str::from_utf8(text.get(..count)?).ok()?;
        Some(Self::from_str_truncated(text))
    }
}

impl<T: Record + Copy + Default> Record for RobotArray<T> {
    const SIZE: usize = 2 + T::SIZE * MAX_ROBOTS;
    const MEM: u64 = mem_around::<Self, T>();
    const DESC: &'static TypeDesc = &TypeDesc {
        name: "RobotArray",
        size: 2 + T::SIZE * MAX_ROBOTS,
        kind: Kind::Struct(&[
            FieldDesc { name: "present", offset: 0, ty: u16::DESC },
            FieldDesc { name: "items", offset: 2, ty: <[T; MAX_ROBOTS]>::DESC },
        ]),
    };
    fn write(&self, out: &mut [u8]) {
        assert_eq!(out.len(), Self::SIZE);
        let (present, slots) = out.split_at_mut(2);
        present.copy_from_slice(&self.mask().to_le_bytes());
        slots.fill(0);
        for (id, item) in self.iter() {
            item.write(&mut slots[slot::<T>(id.index())]);
        }
    }
    fn read(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::SIZE {
            return None;
        }
        let (present, slots) = bytes.split_at(2);
        let present = u16::read(present)?;
        let mut out = Self::new();
        for id in RobotId::all().filter(|id| present & (1 << id.index()) != 0) {
            out.insert(id, T::read(&slots[slot::<T>(id.index())])?);
        }
        Some(out)
    }
}

/// A struct of same-typed numbers, written field after field.
macro_rules! numbers_struct {
    ($ty:ident { $($field:ident),+ }: $elem:ident, $new:expr) => {
        impl Record for $ty {
            const SIZE: usize = [$(stringify!($field)),+].len() * size_of::<$elem>();
            const DESC: &'static TypeDesc = &TypeDesc {
                name: stringify!($ty),
                size: [$(stringify!($field)),+].len() * size_of::<$elem>(),
                kind: Kind::Struct({
                    const NAMES: &[&str] = &[$(stringify!($field)),+];
                    const FIELDS: [FieldDesc; NAMES.len()] = {
                        let mut fields = [const { FieldDesc { name: "", offset: 0, ty: $elem::DESC } }; NAMES.len()];
                        let mut index = 0;
                        while index < NAMES.len() {
                            fields[index] =
                                FieldDesc { name: NAMES[index], offset: index * size_of::<$elem>(), ty: $elem::DESC };
                            index += 1;
                        }
                        fields
                    };
                    &FIELDS
                }),
            };
            #[inline]
            fn write(&self, out: &mut [u8]) {
                [$(self.$field),+].write(out);
            }
            #[inline]
            fn read(bytes: &[u8]) -> Option<Self> {
                let [$($field),+] = Record::read(bytes)?;
                Some($new($($field),+))
            }
        }
    };
}
numbers_struct!(Vec2 { x, y }: f32, Vec2::new);
numbers_struct!(Vec3 { x, y, z }: f32, Vec3::new);
numbers_struct!(DVec2 { x, y }: f64, DVec2::new);
numbers_struct!(DVec3 { x, y, z }: f64, DVec3::new);

/// A wrapper around one number, described as a struct with one field so a viewer can show
/// the unit from the type name.
macro_rules! newtype {
    ($ty:ident($field:literal: $inner:ident), $get:expr, $new:expr) => {
        impl Record for $ty {
            const SIZE: usize = size_of::<$inner>();
            const DESC: &'static TypeDesc = &TypeDesc {
                name: stringify!($ty),
                size: size_of::<$inner>(),
                kind: Kind::Struct(&[FieldDesc { name: $field, offset: 0, ty: $inner::DESC }]),
            };
            #[inline]
            fn write(&self, out: &mut [u8]) {
                let get: fn(&$ty) -> $inner = $get;
                get(self).write(out);
            }
            #[inline]
            fn read(bytes: &[u8]) -> Option<Self> {
                let new: fn($inner) -> Option<$ty> = $new;
                new($inner::read(bytes)?)
            }
        }
    };
}
newtype!(Angle("rad": f32), |a| a.rad(), |rad| Some(Angle::from_rad(rad)));
newtype!(Timestamp("ns": i64), |t| t.as_nanos(), |ns| Some(Timestamp::from_nanos(ns)));
newtype!(Duration("ns": i64), |d| d.as_nanos(), |ns| Some(Duration::from_nanos(ns)));
newtype!(RobotId("id": u8), |id| id.get(), |id| RobotId::new(id as u32));

impl Record for TeamColor {
    const SIZE: usize = 1;
    const DESC: &'static TypeDesc = &TypeDesc {
        name: "TeamColor",
        size: 1,
        kind: Kind::Enum(&[
            VariantDesc { name: "Yellow", tag: 0, fields: &[] },
            VariantDesc { name: "Blue", tag: 1, fields: &[] },
        ]),
    };
    #[inline]
    fn write(&self, out: &mut [u8]) {
        out.copy_from_slice(&[*self as u8]);
    }
    #[inline]
    fn read(bytes: &[u8]) -> Option<Self> {
        match bytes {
            [0] => Some(Self::Yellow),
            [1] => Some(Self::Blue),
            _ => None,
        }
    }
}

/// The encoding of `value` as a new vector. For tests and tools; hot paths write into a
/// buffer they already own.
pub fn to_bytes<T: Record>(value: &T) -> Vec<u8> {
    let mut bytes = vec![0; T::SIZE];
    value.write(&mut bytes);
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip<T: Record + PartialEq + core::fmt::Debug>(value: T) -> Vec<u8> {
        let bytes = to_bytes(&value);
        assert_eq!(bytes.len(), T::SIZE);
        assert_eq!(T::DESC.size, T::SIZE);
        assert_eq!(T::read(&bytes), Some(value));
        bytes
    }

    #[test]
    fn numbers_are_little_endian() {
        assert_eq!(round_trip(0x1234_5678_u32), [0x78, 0x56, 0x34, 0x12]);
        assert_eq!(round_trip(-2_i16), [0xfe, 0xff]);
        assert_eq!(round_trip(1.0_f32), [0, 0, 0x80, 0x3f]);
        round_trip(u64::MAX);
        round_trip(f64::MIN_POSITIVE);
        assert_eq!(round_trip(true), [1]);
        assert_eq!(bool::read(&[2]), None);
        assert_eq!(u32::read(&[0; 3]), None);
    }

    #[test]
    fn base_types() {
        assert_eq!(round_trip(Vec2::new(1.0, 2.0)).len(), 8);
        round_trip(Vec3::new(1.0, 2.0, 3.0));
        round_trip(DVec2::new(1.0, 2.0));
        round_trip(DVec3::new(1.0, 2.0, 3.0));
        round_trip(Angle::from_deg(30.0));
        round_trip(Timestamp::from_nanos(-5));
        round_trip(Duration::from_millis(16));
        round_trip(RobotId::from_index(7));
        round_trip(TeamColor::Blue);
        assert_eq!(RobotId::read(&[16]), None);
        assert_eq!(TeamColor::read(&[2]), None);
        let Kind::Struct(fields) = &Vec3::DESC.kind else { panic!() };
        assert_eq!(
            fields.iter().map(|f| (f.name, f.offset)).collect::<Vec<_>>(),
            [("x", 0), ("y", 4), ("z", 8)]
        );
    }

    #[test]
    fn containers_have_one_encoding_per_content() {
        let mut a: FixedVec<u16, 3> = [7, 8, 9].into_iter().collect();
        a.pop();
        a.remove(0);
        let b: FixedVec<u16, 3> = [8].into_iter().collect();
        assert_eq!(round_trip(a), [1, 0, 0, 0, 8, 0, 0, 0, 0, 0]);
        assert_eq!(to_bytes(&a), to_bytes(&b));
        assert_eq!(FixedVec::<u16, 3>::read(&[4, 0, 0, 0, 0, 0, 0, 0, 0, 0]), None, "count past capacity");

        let mut r: Ring<u8, 3> = Ring::new();
        for value in 1..=5 {
            r.push(value);
        }
        assert_eq!(round_trip(r), [3, 0, 0, 0, 3, 4, 5]);

        let s: FixedStr<4> = "hé".into();
        assert_eq!(round_trip(s), [3, 0, b'h', 0xc3, 0xa9, 0]);
        assert_eq!(FixedStr::<4>::read(&[1, 0, 0xff, 0, 0, 0]), None, "not UTF-8");
        assert_eq!(FixedStr::<4>::read(&[5, 0, 0, 0, 0, 0]), None, "count past capacity");

        let mut robots: RobotArray<u8> = RobotArray::new();
        robots.insert(RobotId::from_index(1), 0xaa);
        robots.insert(RobotId::from_index(15), 0xbb);
        let bytes = round_trip(robots);
        assert_eq!(&bytes[..4], [0x02, 0x80, 0, 0xaa]);
        assert_eq!(bytes[17], 0xbb);

        assert_eq!(round_trip(Some(0x0102_u16)), [1, 2, 1]);
        assert_eq!(round_trip(None::<u16>), [0, 0, 0]);
        assert_eq!(Option::<u16>::read(&[2, 0, 0]), None);
        assert_eq!(Option::<u16>::read(&[0]), None, "too short");
        assert_eq!(Option::<u16>::read(&[0, 0, 0, 0]), None, "too long");
        assert_eq!(Option::<u16>::read(&[0, 9, 9]), Some(None), "unused bytes are not checked");
        round_trip([[1_u8, 2], [3, 4], [5, 6]]);
        assert_eq!(<[bool; 2]>::read(&[1, 2]), None);
    }

    #[test]
    fn layout_hash_sees_every_change() {
        let hash = layout_hash(Vec2::DESC);
        // Pinned: old recordings carry this value, and every platform must agree on it.
        assert_eq!(hash, 0x5665_9c32_8b16_6a1b);
        assert_ne!(hash, layout_hash(Vec3::DESC));
        assert_ne!(hash, layout_hash(DVec2::DESC));
        assert_ne!(layout_hash(<[u8; 4]>::DESC), layout_hash(<[u8; 5]>::DESC));
        assert_ne!(layout_hash(FixedVec::<u8, 4>::DESC), layout_hash(Ring::<u8, 4>::DESC));
        assert_ne!(layout_hash(Timestamp::DESC), layout_hash(Duration::DESC));
        assert_ne!(layout_hash(Option::<u8>::DESC), layout_hash(Option::<i8>::DESC));
    }
}
