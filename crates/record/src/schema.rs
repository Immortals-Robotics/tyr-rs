//! Type descriptions that travel with the recording, and decoding by them.
//!
//! [`describe`] serialises a [`TypeDesc`] once per session; [`Schema`] is the owned copy a
//! reader rebuilds from it, and [`Schema::decode`] turns any message into a [`Value`] tree
//! without the Rust type.
//!
//! A node is, with little-endian numbers and `text` as a `u16` byte count and UTF-8:
//!
//! ```text
//! text name, u32 size, u8 kind, then by kind:
//!   0..=10  bool u8 u16 u32 u64 i8 i16 i32 i64 f32 f64: nothing
//!   11 struct    fields
//!   12 enum      u16 count, then per variant: text name, u8 tag, fields
//!   13 array     u32 length, node
//!   14 vec       u32 capacity, node
//!   15 str       u32 capacity
//!   16 option    node
//! fields: u16 count, then per field: text name, u32 offset, node
//! ```

use base::schema::{FieldDesc, Kind, Record, TypeDesc};

/// An owned [`TypeDesc`]. One that came from [`Schema::parse`] is consistent: every part
/// lies inside its parent, and the fields of a struct do not overlap.
#[derive(Debug, Clone, PartialEq)]
pub struct Schema {
    pub name: String,
    pub size: usize,
    pub kind: SchemaKind,
}

/// The owned form of [`Kind`]; the layouts are documented there.
#[derive(Debug, Clone, PartialEq)]
pub enum SchemaKind {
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
    Struct(Vec<Field>),
    Enum(Vec<Variant>),
    Array { elem: Box<Schema>, len: usize },
    Vec { elem: Box<Schema>, cap: usize },
    Str { cap: usize },
    Option(Box<Schema>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    pub name: String,
    pub offset: usize,
    pub ty: Schema,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Variant {
    pub name: String,
    pub tag: u8,
    pub fields: Vec<Field>,
}

/// A decoded message. Names are borrowed from the schema, text from the message.
#[derive(Debug, Clone, PartialEq)]
pub enum Value<'a> {
    Bool(bool),
    /// Every unsigned integer type.
    Uint(u64),
    /// Every signed integer type.
    Int(i64),
    F32(f32),
    F64(f64),
    Struct(Vec<(&'a str, Value<'a>)>),
    Enum {
        variant: &'a str,
        fields: Vec<(&'a str, Value<'a>)>,
    },
    /// An array or the filled part of a vec. Empty for elements of size zero.
    List(Vec<Value<'a>>),
    Str(&'a str),
    Option(Option<Box<Value<'a>>>),
    /// The robots present in a `RobotArray`, by id.
    Robots(Vec<(usize, Value<'a>)>),
}

impl<'a> Value<'a> {
    /// A field of a struct or of the active enum variant.
    pub fn field(&self, name: &str) -> Option<&Value<'a>> {
        match self {
            Self::Struct(fields) | Self::Enum { fields, .. } => {
                fields.iter().find(|(field, _)| *field == name).map(|(_, value)| value)
            }
            _ => None,
        }
    }
}

/// Serialises a type description in the form [`Schema::parse`] reads.
pub fn describe(desc: &TypeDesc) -> Vec<u8> {
    fn text(out: &mut Vec<u8>, text: &str) {
        out.extend((text.len() as u16).to_le_bytes());
        out.extend(text.as_bytes());
    }
    fn number(out: &mut Vec<u8>, number: usize) {
        out.extend((number as u32).to_le_bytes());
    }
    fn fields(out: &mut Vec<u8>, fields: &[FieldDesc]) {
        out.extend((fields.len() as u16).to_le_bytes());
        for field in fields {
            text(out, field.name);
            number(out, field.offset);
            node(out, field.ty);
        }
    }
    fn node(out: &mut Vec<u8>, desc: &TypeDesc) {
        text(out, desc.name);
        number(out, desc.size);
        out.push(match &desc.kind {
            Kind::Bool => 0,
            Kind::U8 => 1,
            Kind::U16 => 2,
            Kind::U32 => 3,
            Kind::U64 => 4,
            Kind::I8 => 5,
            Kind::I16 => 6,
            Kind::I32 => 7,
            Kind::I64 => 8,
            Kind::F32 => 9,
            Kind::F64 => 10,
            Kind::Struct(_) => 11,
            Kind::Enum(_) => 12,
            Kind::Array { .. } => 13,
            Kind::Vec { .. } => 14,
            Kind::Str { .. } => 15,
            Kind::Option(_) => 16,
        });
        match &desc.kind {
            Kind::Struct(list) => fields(out, list),
            Kind::Enum(variants) => {
                out.extend((variants.len() as u16).to_le_bytes());
                for variant in *variants {
                    text(out, variant.name);
                    out.push(variant.tag);
                    fields(out, variant.fields);
                }
            }
            Kind::Array { elem, len: count } | Kind::Vec { elem, cap: count } => {
                number(out, *count);
                node(out, elem);
            }
            Kind::Str { cap } => number(out, *cap),
            Kind::Option(value) => node(out, value),
            _ => {}
        }
    }
    let mut out = Vec::new();
    node(&mut out, desc);
    out
}

/// Deeper nesting than any real message, and shallow enough to recurse on.
const MAX_DEPTH: usize = 64;

impl Schema {
    /// `None` when the bytes are not a description or describe an impossible layout.
    pub fn parse(mut bytes: &[u8]) -> Option<Self> {
        let schema = parse_node(&mut bytes, 0)?;
        bytes.is_empty().then_some(schema)
    }

    /// Decodes a message of this type. `None` when the bytes are not an encoding of it, by
    /// the same rules as [`Record::read`].
    pub fn decode<'a>(&'a self, bytes: &'a [u8]) -> Option<Value<'a>> {
        if bytes.len() != self.size {
            return None;
        }
        fn list<'a>(elem: &'a Schema, bytes: &'a [u8]) -> Option<Vec<Value<'a>>> {
            // Every element is at least a byte, so `bytes` bounds the work. Elements without
            // a size would not be bounded, and have nothing to show.
            if elem.size == 0 {
                return Some(Vec::new());
            }
            bytes.chunks_exact(elem.size).map(|item| elem.decode(item)).collect()
        }
        Some(match &self.kind {
            SchemaKind::Bool => Value::Bool(bool::read(bytes)?),
            SchemaKind::U8 => Value::Uint(u8::read(bytes)?.into()),
            SchemaKind::U16 => Value::Uint(u16::read(bytes)?.into()),
            SchemaKind::U32 => Value::Uint(u32::read(bytes)?.into()),
            SchemaKind::U64 => Value::Uint(u64::read(bytes)?),
            SchemaKind::I8 => Value::Int(i8::read(bytes)?.into()),
            SchemaKind::I16 => Value::Int(i16::read(bytes)?.into()),
            SchemaKind::I32 => Value::Int(i32::read(bytes)?.into()),
            SchemaKind::I64 => Value::Int(i64::read(bytes)?),
            SchemaKind::F32 => Value::F32(f32::read(bytes)?),
            SchemaKind::F64 => Value::F64(f64::read(bytes)?),
            SchemaKind::Struct(fields) => match robot_array(&self.name, fields) {
                Some((elem, len)) => {
                    let (present, slots) = bytes.split_at_checked(2)?;
                    let present = u16::read(present)?;
                    // An absent slot is zeros, which need not be a value of the type.
                    let robots = (0..len).filter(|id| present & (1 << id) != 0);
                    let robots = robots.map(|id| {
                        let slot = slots.get(id * elem.size..(id + 1) * elem.size)?;
                        Some((id, elem.decode(slot)?))
                    });
                    Value::Robots(robots.collect::<Option<_>>()?)
                }
                None => Value::Struct(decode_fields(fields, bytes)?),
            },
            SchemaKind::Enum(variants) => {
                let tag = *bytes.first()?;
                let variant = variants.iter().find(|variant| variant.tag == tag)?;
                Value::Enum { variant: &variant.name, fields: decode_fields(&variant.fields, bytes)? }
            }
            SchemaKind::Array { elem, .. } => Value::List(list(elem, bytes)?),
            SchemaKind::Vec { elem, cap } => {
                let (count, slots) = bytes.split_at_checked(4)?;
                let count = u32::read(count)? as usize;
                if count > *cap {
                    return None;
                }
                Value::List(list(elem, slots.get(..count * elem.size)?)?)
            }
            SchemaKind::Str { .. } => {
                let (count, text) = bytes.split_at_checked(2)?;
                let count = u16::read(count)? as usize;
                Value::Str(std::str::from_utf8(text.get(..count)?).ok()?)
            }
            SchemaKind::Option(value) => match bytes.split_first()? {
                (0, _) => Value::Option(None),
                (1, bytes) => Value::Option(Some(Box::new(value.decode(bytes)?))),
                _ => return None,
            },
        })
    }
}

fn decode_fields<'a>(fields: &'a [Field], bytes: &'a [u8]) -> Option<Vec<(&'a str, Value<'a>)>> {
    fields
        .iter()
        .map(|field| {
            let bytes = bytes.get(field.offset..field.offset + field.ty.size)?;
            Some((field.name.as_str(), field.ty.decode(bytes)?))
        })
        .collect()
}

/// The element type and the slots when this is the description of a `base` `RobotArray`. The
/// build that wrote it may have had room for another number of robots than this one.
fn robot_array<'a>(name: &str, fields: &'a [Field]) -> Option<(&'a Schema, usize)> {
    match fields {
        [present, items]
            if name == "RobotArray" && present.ty.kind == SchemaKind::U16 && items.offset == 2 =>
        {
            match &items.ty.kind {
                SchemaKind::Array { elem, len } if *len <= u16::BITS as usize => Some((elem, *len)),
                _ => None,
            }
        }
        _ => None,
    }
}

fn take<'a>(bytes: &mut &'a [u8], len: usize) -> Option<&'a [u8]> {
    let (head, tail) = bytes.split_at_checked(len)?;
    *bytes = tail;
    Some(head)
}
fn parse_u16(bytes: &mut &[u8]) -> Option<usize> {
    u16::read(take(bytes, 2)?).map(usize::from)
}
fn parse_u32(bytes: &mut &[u8]) -> Option<usize> {
    u32::read(take(bytes, 4)?).map(|value| value as usize)
}
fn parse_text(bytes: &mut &[u8]) -> Option<String> {
    let len = parse_u16(bytes)?;
    std::str::from_utf8(take(bytes, len)?).ok().map(str::to_owned)
}

/// Fields that start at `from` or later and end by `size`, in order and without overlap, so
/// that the work of decoding stays in proportion to the message.
fn parse_fields(bytes: &mut &[u8], mut from: usize, size: usize, depth: usize) -> Option<Vec<Field>> {
    let count = parse_u16(bytes)?;
    let mut fields = Vec::new();
    for _ in 0..count {
        let field =
            Field { name: parse_text(bytes)?, offset: parse_u32(bytes)?, ty: parse_node(bytes, depth + 1)? };
        let end = field.offset.checked_add(field.ty.size)?;
        if field.offset < from || end > size {
            return None;
        }
        from = end;
        fields.push(field);
    }
    Some(fields)
}

fn parse_node(bytes: &mut &[u8], depth: usize) -> Option<Schema> {
    if depth > MAX_DEPTH {
        return None;
    }
    let name = parse_text(bytes)?;
    let size = parse_u32(bytes)?;
    let (kind, expected) = match u8::read(take(bytes, 1)?)? {
        0 => (SchemaKind::Bool, 1),
        1 => (SchemaKind::U8, 1),
        2 => (SchemaKind::U16, 2),
        3 => (SchemaKind::U32, 4),
        4 => (SchemaKind::U64, 8),
        5 => (SchemaKind::I8, 1),
        6 => (SchemaKind::I16, 2),
        7 => (SchemaKind::I32, 4),
        8 => (SchemaKind::I64, 8),
        9 => (SchemaKind::F32, 4),
        10 => (SchemaKind::F64, 8),
        11 => (SchemaKind::Struct(parse_fields(bytes, 0, size, depth)?), size),
        12 => {
            let count = parse_u16(bytes)?;
            let mut variants = Vec::new();
            for _ in 0..count {
                let name = parse_text(bytes)?;
                let tag = u8::read(take(bytes, 1)?)?;
                variants.push(Variant { name, tag, fields: parse_fields(bytes, 1, size, depth)? });
            }
            (SchemaKind::Enum(variants), size.max(1))
        }
        13 => {
            let len = parse_u32(bytes)?;
            let elem = Box::new(parse_node(bytes, depth + 1)?);
            let expected = elem.size.checked_mul(len)?;
            (SchemaKind::Array { elem, len }, expected)
        }
        14 => {
            let cap = parse_u32(bytes)?;
            let elem = Box::new(parse_node(bytes, depth + 1)?);
            let expected = elem.size.checked_mul(cap)?.checked_add(4)?;
            (SchemaKind::Vec { elem, cap }, expected)
        }
        15 => {
            let cap = parse_u32(bytes)?;
            (SchemaKind::Str { cap }, cap.checked_add(2)?)
        }
        16 => {
            let value = Box::new(parse_node(bytes, depth + 1)?);
            let expected = value.size.checked_add(1)?;
            (SchemaKind::Option(value), expected)
        }
        _ => return None,
    };
    (size == expected).then_some(Schema { name, size, kind })
}

#[cfg(test)]
mod tests {
    use base::containers::{FixedStr, FixedVec, RobotArray};
    use base::ids::RobotId;
    use base::schema::{VariantDesc, to_bytes};
    use types::*;

    use super::*;

    /// Hand-written impls of the shape the derive produces.
    mod types {
        use super::*;

        #[derive(Clone, Copy, Debug, PartialEq, Default)]
        pub(super) enum Role {
            #[default]
            Idle,
            Mark {
                opponent: u8,
                gap: f32,
            },
        }

        impl Record for Role {
            const SIZE: usize = 6;
            const DESC: &'static TypeDesc = &TypeDesc {
                name: "Role",
                size: 6,
                kind: Kind::Enum(&[
                    // Zero is not a tag, so a zeroed slot is not a `Role`.
                    VariantDesc { name: "Idle", tag: 1, fields: &[] },
                    VariantDesc {
                        name: "Mark",
                        tag: 2,
                        fields: &[
                            FieldDesc { name: "opponent", offset: 1, ty: u8::DESC },
                            FieldDesc { name: "gap", offset: 2, ty: f32::DESC },
                        ],
                    },
                ]),
            };
            fn write(&self, out: &mut [u8]) {
                out.fill(0);
                match self {
                    Self::Idle => out[0] = 1,
                    Self::Mark { opponent, gap } => {
                        out[0] = 2;
                        out[1] = *opponent;
                        gap.write(&mut out[2..6]);
                    }
                }
            }
            fn read(bytes: &[u8]) -> Option<Self> {
                match bytes.first()? {
                    1 => Some(Self::Idle),
                    2 => Some(Self::Mark { opponent: bytes[1], gap: f32::read(&bytes[2..6])? }),
                    _ => None,
                }
            }
        }

        #[derive(Clone, Copy, Debug, PartialEq, Default)]
        pub(super) struct Plan {
            pub(super) name: FixedStr<8>,
            pub(super) kicker: Option<RobotId>,
            pub(super) scores: FixedVec<i16, 4>,
            pub(super) roles: RobotArray<Role>,
        }

        type Name = FixedStr<8>;
        type Kicker = Option<RobotId>;
        type Scores = FixedVec<i16, 4>;
        type Roles = RobotArray<Role>;
        const AT: [usize; 5] = [
            0,
            Name::SIZE,
            Name::SIZE + Kicker::SIZE,
            Name::SIZE + Kicker::SIZE + Scores::SIZE,
            Name::SIZE + Kicker::SIZE + Scores::SIZE + Roles::SIZE,
        ];

        impl Record for Plan {
            const SIZE: usize = AT[4];
            const DESC: &'static TypeDesc = &TypeDesc {
                name: "Plan",
                size: AT[4],
                kind: Kind::Struct(&[
                    FieldDesc { name: "name", offset: AT[0], ty: Name::DESC },
                    FieldDesc { name: "kicker", offset: AT[1], ty: Kicker::DESC },
                    FieldDesc { name: "scores", offset: AT[2], ty: Scores::DESC },
                    FieldDesc { name: "roles", offset: AT[3], ty: Roles::DESC },
                ]),
            };
            fn write(&self, out: &mut [u8]) {
                self.name.write(&mut out[AT[0]..AT[1]]);
                self.kicker.write(&mut out[AT[1]..AT[2]]);
                self.scores.write(&mut out[AT[2]..AT[3]]);
                self.roles.write(&mut out[AT[3]..AT[4]]);
            }
            fn read(bytes: &[u8]) -> Option<Self> {
                Some(Self {
                    name: Record::read(&bytes[AT[0]..AT[1]])?,
                    kicker: Record::read(&bytes[AT[1]..AT[2]])?,
                    scores: Record::read(&bytes[AT[2]..AT[3]])?,
                    roles: Record::read(&bytes[AT[3]..AT[4]])?,
                })
            }
        }
    }

    fn plan() -> Plan {
        let mut roles = RobotArray::new();
        roles.insert(RobotId::from_index(2), Role::Idle);
        roles.insert(RobotId::from_index(9), Role::Mark { opponent: 4, gap: 250.5 });
        Plan {
            name: "press".into(),
            kicker: Some(RobotId::from_index(9)),
            scores: [-3, 700].into_iter().collect(),
            roles,
        }
    }

    #[test]
    fn a_nested_type_decodes_without_its_rust_type() {
        let schema = Schema::parse(&describe(Plan::DESC)).unwrap();
        assert_eq!((schema.name.as_str(), schema.size), ("Plan", Plan::SIZE));
        let bytes = to_bytes(&plan());
        let value = schema.decode(&bytes).unwrap();
        assert_eq!(value.field("name"), Some(&Value::Str("press")));
        assert_eq!(
            value.field("kicker"),
            Some(&Value::Option(Some(Box::new(Value::Struct(vec![("id", Value::Uint(9))])))))
        );
        assert_eq!(value.field("scores"), Some(&Value::List(vec![Value::Int(-3), Value::Int(700)])));
        let mark = Value::Enum {
            variant: "Mark",
            fields: vec![("opponent", Value::Uint(4)), ("gap", Value::F32(250.5))],
        };
        assert_eq!(
            value.field("roles"),
            Some(&Value::Robots(vec![(2, Value::Enum { variant: "Idle", fields: vec![] }), (9, mark)]))
        );
        assert_eq!(value.field("nothing"), None);
        assert_eq!(schema.decode(&bytes[1..]), None);
    }

    #[test]
    fn a_robot_array_of_a_build_with_fewer_robots_decodes() {
        const SLOTS: usize = 12;
        static ITEMS: TypeDesc = TypeDesc {
            name: "array",
            size: SLOTS * Role::SIZE,
            kind: Kind::Array { elem: Role::DESC, len: SLOTS },
        };
        static OLD: TypeDesc = TypeDesc {
            name: "RobotArray",
            size: 2 + SLOTS * Role::SIZE,
            kind: Kind::Struct(&[
                FieldDesc { name: "present", offset: 0, ty: u16::DESC },
                FieldDesc { name: "items", offset: 2, ty: &ITEMS },
            ]),
        };
        let mut bytes = [0; 2 + SLOTS * Role::SIZE];
        bytes[0] = 1 << 2;
        Role::Idle.write(&mut bytes[2 + 2 * Role::SIZE..][..Role::SIZE]);
        let schema = Schema::parse(&describe(&OLD)).unwrap();
        let idle = Value::Enum { variant: "Idle", fields: vec![] };
        assert_eq!(schema.decode(&bytes), Some(Value::Robots(vec![(2, idle)])));
    }

    #[test]
    fn decode_rejects_what_read_rejects() {
        let cases: [(&TypeDesc, &[u8]); 5] = [
            (bool::DESC, &[2]),
            (Option::<u8>::DESC, &[2, 0]),
            (FixedVec::<u8, 2>::DESC, &[3, 0, 0, 0, 1, 1]),
            (FixedStr::<2>::DESC, &[1, 0, 0xff, 0]),
            (Role::DESC, &[0; 6]),
        ];
        for (desc, bytes) in cases {
            let schema = Schema::parse(&describe(desc)).unwrap();
            assert_eq!(schema.decode(bytes), None, "{}", desc.name);
        }
    }

    #[test]
    fn impossible_layouts_are_rejected() {
        static HUGE: TypeDesc = TypeDesc { name: "", size: 8, kind: Kind::Array { elem: u8::DESC, len: 9 } };
        static OUTSIDE: TypeDesc = TypeDesc {
            name: "",
            size: 4,
            kind: Kind::Struct(&[FieldDesc { name: "a", offset: 1, ty: u32::DESC }]),
        };
        static OVERLAP: TypeDesc = TypeDesc {
            name: "",
            size: 4,
            kind: Kind::Struct(&[
                FieldDesc { name: "a", offset: 0, ty: u32::DESC },
                FieldDesc { name: "b", offset: 2, ty: u16::DESC },
            ]),
        };
        for desc in [&HUGE, &OUTSIDE, &OVERLAP] {
            assert_eq!(Schema::parse(&describe(desc)), None);
        }
        // Option of Option of ...: must not exhaust the stack.
        let node = [0, 0, 0, 0, 0, 0, 16];
        assert_eq!(Schema::parse(&node.repeat(100_000)), None);
    }

    #[test]
    fn damaged_schemas_and_messages_never_panic() {
        let seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut state = seed;
        let mut random = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as usize
        };
        let (good, message) = (describe(Plan::DESC), to_bytes(&plan()));
        let mut parsed = 0;
        for _ in 0..20_000 {
            let (mut bytes, mut message) = (good.clone(), message.clone());
            for _ in 0..1 + random() % 3 {
                let at = random() % bytes.len();
                bytes[at] = random() as u8;
                let at = random() % message.len();
                message[at] = random() as u8;
            }
            bytes.truncate(if random() % 4 == 0 { random() % bytes.len() } else { bytes.len() });
            if let Some(schema) = Schema::parse(&bytes) {
                parsed += 1;
                message.resize(schema.size.min(1 << 16), 0);
                let _ = schema.decode(&message);
            }
        }
        assert!(parsed > 1_000, "only {parsed} parsed, seed {seed:#x}");
    }
}
