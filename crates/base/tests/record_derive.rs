//! `#[derive(Record)]` against the encoding that `base::schema` describes.

use base::schema::{FieldDesc, Kind, TypeDesc, layout_hash, state_hash, to_bytes};
use base::{
    Angle, Duration, FixedStr, FixedVec, Record, Ring, RobotArray, RobotId, TeamColor, Timestamp, Vec2,
};

/// Encodes, checks that every byte is written and that the description agrees with the
/// size, decodes, and returns the bytes.
#[track_caller]
fn round_trip<T: Record + PartialEq + std::fmt::Debug>(value: T) -> Vec<u8> {
    let bytes = to_bytes(&value);
    let mut dirty = vec![0xAA; T::SIZE];
    value.write(&mut dirty);
    assert_eq!(bytes, dirty, "some bytes were left as they were");
    assert_eq!(T::DESC.size, T::SIZE);
    assert_eq!(T::read(&bytes).as_ref(), Some(&value));
    assert_eq!(T::read(&bytes[..T::SIZE - 1]), None, "one byte short");
    assert_eq!(T::read(&[&bytes[..], &[0]].concat()), None, "one byte long");
    bytes
}

fn offsets(fields: &[FieldDesc]) -> Vec<(&str, usize, &str)> {
    fields.iter().map(|field| (field.name, field.offset, field.ty.name)).collect()
}

fn struct_fields(desc: &'static TypeDesc) -> &'static [FieldDesc] {
    let Kind::Struct(fields) = desc.kind else { panic!("{} is not a struct", desc.name) };
    fields
}

#[derive(Record, Debug, Clone, Copy, PartialEq, Default)]
struct Mixed {
    small: u8,
    big: u32,
    r#type: i16,
    flag: bool,
}

#[derive(Record, Debug, Clone, Copy, PartialEq, Default)]
struct Pair(u16, Mixed);

#[derive(Record, Debug, Clone, Copy, PartialEq)]
struct Unit;

#[derive(Record, Debug, Clone, Copy, PartialEq)]
enum Shape {
    None,
    Circle { center: Vec2, radius: f32 },
    Code(u8, u16),
}

#[derive(Record, Debug, Clone, Copy, PartialEq)]
enum Mode {
    Idle,
    Run = 7,
    Stop,
    Last = 0xff,
}

#[derive(Record, Debug, Clone, PartialEq)]
struct Everything<T: Copy + Default, const N: usize> {
    at: Timestamp,
    took: Duration,
    heading: Angle,
    team: TeamColor,
    maybe: Option<Shape>,
    list: FixedVec<T, N>,
    grid: [[Mode; 2]; 3],
    robots: RobotArray<Pair>,
    name: FixedStr<6>,
}

#[test]
fn a_struct_is_its_fields_back_to_back() {
    let value = Mixed { small: 1, big: 0x0203_0405, r#type: -2, flag: true };
    assert_eq!(round_trip(value), [1, 5, 4, 3, 2, 0xfe, 0xff, 1]);
    assert_eq!(Mixed::DESC.name, "Mixed");
    assert_eq!(
        offsets(struct_fields(Mixed::DESC)),
        [("small", 0, "u8"), ("big", 1, "u32"), ("type", 5, "i16"), ("flag", 7, "bool")]
    );

    assert_eq!(round_trip(Pair(0x0102, value)), [2, 1, 1, 5, 4, 3, 2, 0xfe, 0xff, 1]);
    assert_eq!(offsets(struct_fields(Pair::DESC)), [("0", 0, "u16"), ("1", 2, "Mixed")]);

    assert_eq!(Unit::SIZE, 0);
    assert_eq!(Unit::read(&to_bytes(&Unit)), Some(Unit));
}

#[test]
fn an_enum_is_a_tag_and_the_active_fields_then_zeros() {
    assert_eq!(Shape::SIZE, 13);
    assert_eq!(round_trip(Shape::None), [0; 13]);
    let circle = Shape::Circle { center: Vec2::new(1.0, -1.0), radius: 2.0 };
    assert_eq!(round_trip(circle), [1, 0, 0, 0x80, 0x3f, 0, 0, 0x80, 0xbf, 0, 0, 0, 0x40]);
    assert_eq!(round_trip(Shape::Code(9, 0x0102)), [2, 9, 2, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]);

    let Kind::Enum(variants) = Shape::DESC.kind else { panic!() };
    let names: Vec<_> = variants.iter().map(|variant| (variant.name, variant.tag)).collect();
    assert_eq!(names, [("None", 0), ("Circle", 1), ("Code", 2)]);
    assert_eq!(offsets(variants[0].fields), []);
    assert_eq!(offsets(variants[1].fields), [("center", 1, "Vec2"), ("radius", 9, "f32")]);
    assert_eq!(offsets(variants[2].fields), [("0", 1, "u8"), ("1", 2, "u16")]);
}

#[test]
fn tags_follow_the_discriminants() {
    for (mode, tag) in [(Mode::Idle, 0), (Mode::Run, 7), (Mode::Stop, 8), (Mode::Last, 255)] {
        assert_eq!(round_trip(mode), [tag]);
        assert_eq!(mode as u8, tag);
    }
    assert_eq!(Mode::read(&[1]), None);
    let mut bytes = to_bytes(&Shape::None);
    bytes[0] = 3;
    assert_eq!(Shape::read(&bytes), None, "unknown tag");
}

#[test]
fn bad_field_bytes_are_refused() {
    let mut bytes = to_bytes(&Mixed::default());
    bytes[7] = 2;
    assert_eq!(Mixed::read(&bytes), None, "a bool of 2");
}

#[test]
fn every_base_type_nests() {
    let mut robots = RobotArray::new();
    robots.insert(RobotId::from_index(3), Pair(1, Mixed { big: 9, ..Mixed::default() }));
    robots.insert(RobotId::from_index(15), Pair::default());
    let full = Everything::<u16, 4> {
        at: Timestamp::from_nanos(1_766_000_000_123_456_789),
        took: Duration::from_millis(-3),
        heading: Angle::from_deg(-170.0),
        team: TeamColor::Blue,
        maybe: Some(Shape::Code(1, 2)),
        list: [5, 6, 7].into_iter().collect(),
        grid: [[Mode::Idle, Mode::Run], [Mode::Stop, Mode::Last], [Mode::Run, Mode::Run]],
        robots,
        name: "hé".into(),
    };
    // 8 + 8 + 4 + 1, Option<Shape> 14, list 4 + 4 * 2, grid 6, robots 2 + 16 * 10, name 2 + 6.
    assert_eq!(Everything::<u16, 4>::SIZE, 21 + 14 + 12 + 6 + 162 + 8);
    round_trip(full.clone());
    round_trip(Everything { maybe: None, list: FixedVec::new(), robots: RobotArray::new(), ..full });

    let mut at = 0;
    for field in struct_fields(Everything::<u16, 4>::DESC) {
        assert_eq!(field.offset, at, "{}", field.name);
        at += field.ty.size;
    }
    assert_eq!(at, Everything::<u16, 4>::SIZE);
    assert_ne!(layout_hash(Everything::<u16, 4>::DESC), layout_hash(Everything::<u16, 5>::DESC));
    assert_ne!(layout_hash(Everything::<u16, 4>::DESC), layout_hash(Everything::<i16, 4>::DESC));
}

/// Hashes types that are all named `T`, so that only the difference under test counts.
macro_rules! hash_of {
    ($($item:tt)*) => {{
        #[derive(Record)]
        #[allow(dead_code)]
        $($item)*
        layout_hash(T::DESC)
    }};
}

#[test]
fn layout_hash_changes_with_the_layout() {
    let layouts = [
        hash_of!(
            struct T {
                a: u16,
                b: u16,
            }
        ),
        hash_of!(
            struct T {
                a: u16,
                c: u16,
            }
        ),
        hash_of!(
            struct T {
                b: u16,
                a: u16,
            }
        ),
        hash_of!(
            struct T {
                a: u16,
                b: i16,
            }
        ),
        hash_of!(
            struct T {
                a: u16,
                b: u16,
                c: u16,
            }
        ),
        hash_of!(
            struct T(u16, u16);
        ),
        hash_of!(
            enum T {
                A,
                B,
            }
        ),
        hash_of!(
            enum T {
                A,
                B,
                C,
            }
        ),
        hash_of!(
            enum T {
                B,
                A,
            }
        ),
        hash_of!(
            enum T {
                A,
                B = 2,
            }
        ),
        hash_of!(
            enum T {
                A,
                B(u8),
            }
        ),
        hash_of!(
            enum T {
                A,
                B { x: u8 },
            }
        ),
    ];
    for (i, a) in layouts.iter().enumerate() {
        for (j, b) in layouts.iter().enumerate().skip(i + 1) {
            assert_ne!(a, b, "layouts {i} and {j}");
        }
    }
    assert_eq!(
        layouts[0],
        hash_of!(
            struct T {
                a: u16,
                b: u16,
            }
        )
    );
}

/// `(layout_hash, state_hash)` of a type named `T`.
macro_rules! hashes_of {
    ($($item:tt)*) => {{
        #[derive(Record)]
        #[allow(dead_code)]
        $($item)*
        (layout_hash(T::DESC), state_hash::<T>())
    }};
}

#[test]
fn state_hash_sees_the_layout_in_memory() {
    let plain = hashes_of!(
        #[repr(C)]
        struct T {
            a: u8,
            b: u32,
        }
    );
    let same = hashes_of!(
        #[repr(C)]
        struct T {
            a: u8,
            b: u32,
        }
    );
    let aligned = hashes_of!(
        #[repr(C, align(16))]
        struct T {
            a: u8,
            b: u32,
        }
    );
    assert_eq!(plain, same);
    assert_eq!(plain.0, aligned.0, "the encoding is the same");
    assert_ne!(plain.1, aligned.1);
}

#[test]
fn state_hash_sees_a_change_that_padding_hides() {
    macro_rules! hashes_around {
        ($repr:meta) => {{
            #[derive(Record, Clone, Copy, Default)]
            #[$repr]
            struct Inner(u8);
            #[derive(Record, Clone, Copy, Default)]
            #[allow(dead_code)]
            #[repr(C)]
            struct InStruct {
                big: u64,
                inner: Inner,
            }
            #[derive(Record)]
            #[allow(dead_code)]
            #[repr(C, u8)]
            enum InEnum {
                None,
                Some { big: u64, inner: Inner },
            }
            assert_eq!((size_of::<InStruct>(), size_of::<InEnum>()), (16, 24));
            (
                [layout_hash(InStruct::DESC), layout_hash(InEnum::DESC)],
                [
                    state_hash::<InStruct>(),
                    state_hash::<InEnum>(),
                    state_hash::<[InStruct; 2]>(),
                    state_hash::<Option<InStruct>>(),
                    state_hash::<FixedVec<InStruct, 2>>(),
                    state_hash::<Ring<InStruct, 2>>(),
                    state_hash::<RobotArray<InStruct>>(),
                ],
            )
        }};
    }
    let (layout, state) = hashes_around!(repr(C));
    let (aligned_layout, aligned_state) = hashes_around!(repr(C, align(4)));
    assert_eq!(layout, aligned_layout);
    for (index, (a, b)) in state.iter().zip(&aligned_state).enumerate() {
        assert_ne!(a, b, "type {index}");
    }
}
