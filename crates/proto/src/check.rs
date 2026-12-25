//! Required fields. prost reads an absent one as its default and does not say so.

use prost::Message;

use crate::Error;
use crate::wire::{self, Value};

/// The required fields of a message and the messages inside it that have some.
/// A test compares every shape with the `.proto` files.
pub(crate) struct Shape {
    name: &'static str,
    required: &'static [u32],
    nested: &'static [(u32, &'static Shape)],
}

const fn flat(name: &'static str, required: &'static [u32]) -> Shape {
    Shape { name, required, nested: &[] }
}

pub(crate) static VISION: Shape =
    Shape { name: "vision.WrapperPacket", required: &[], nested: &[(1, &DETECTION), (2, &GEOMETRY)] };
static DETECTION: Shape = Shape {
    name: "vision.DetectionFrame",
    required: &[1, 2, 3, 4],
    nested: &[(5, &BALL), (6, &ROBOT), (7, &ROBOT)],
};
static BALL: Shape = flat("vision.DetectionBall", &[1, 3, 4, 6, 7]);
static ROBOT: Shape = flat("vision.DetectionRobot", &[1, 3, 4, 6, 7]);
static GEOMETRY: Shape = Shape {
    name: "vision.GeometryData",
    required: &[1],
    nested: &[(1, &FIELD_SIZE), (2, &CALIBRATION), (3, &MODELS)],
};
static FIELD_SIZE: Shape =
    Shape { name: "vision.GeometryFieldSize", required: &[1, 2, 3, 4, 5], nested: &[(6, &LINE), (7, &ARC)] };
static LINE: Shape = Shape {
    name: "vision.FieldLineSegment",
    required: &[1, 2, 3, 4],
    nested: &[(2, &VECTOR2F), (3, &VECTOR2F)],
};
static ARC: Shape =
    Shape { name: "vision.FieldCircularArc", required: &[1, 2, 3, 4, 5, 6], nested: &[(2, &VECTOR2F)] };
static VECTOR2F: Shape = flat("vision.Vector2f", &[1, 2]);
static CALIBRATION: Shape =
    flat("vision.GeometryCameraCalibration", &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
static MODELS: Shape =
    Shape { name: "vision.GeometryModels", required: &[], nested: &[(1, &STRAIGHT), (2, &CHIP)] };
static STRAIGHT: Shape = flat("vision.BallModelStraightTwoPhase", &[1, 2, 3]);
static CHIP: Shape = flat("vision.BallModelChipFixedLoss", &[1, 2, 3]);

/// Game events (fields 16 and 17) are not checked: they explain a command and do not carry one, so
/// an incomplete event must not cost the packet. One that is not valid protobuf still does, because
/// prost decodes the whole packet first.
pub(crate) static REFEREE: Shape = Shape {
    name: "referee.Referee",
    required: &[1, 2, 4, 5, 6, 7, 8],
    nested: &[(7, &TEAM_INFO), (8, &TEAM_INFO), (9, &POINT)],
};
static TEAM_INFO: Shape = flat("referee.Referee.TeamInfo", &[1, 2, 3, 5, 6, 7, 8]);
static POINT: Shape = flat("referee.Referee.Point", &[1, 2]);

pub(crate) static SIM_FEEDBACK: Shape =
    Shape { name: "sim.RobotControlResponse", required: &[], nested: &[(2, &FEEDBACK)] };
static FEEDBACK: Shape = flat("sim.RobotFeedback", &[1]);

/// Slightly stricter than protobuf: it rejects groups, and a nested message that is sent in
/// several incomplete parts to be merged. No known sender does either.
pub(crate) fn scan(mut buf: &[u8], shape: &'static Shape) -> Result<(), Error> {
    let mut seen = 0u32;
    while let Some((number, value)) = wire::field(&mut buf)? {
        seen |= 1u32.checked_shl(number).unwrap_or(0);
        if let Value::Bytes(inner) = value
            && let Some((_, nested)) = shape.nested.iter().find(|(n, _)| *n == number)
        {
            scan(inner, nested)?;
        }
    }
    match shape.required.iter().find(|&&n| seen & 1 << n == 0) {
        Some(&field) => Err(Error::Missing { message: shape.name, field }),
        None => Ok(()),
    }
}

/// Decodes a received packet and checks its required fields.
pub(crate) fn decode<M: Message + Default>(buf: &[u8], shape: &'static Shape) -> Result<M, Error> {
    if buf.is_empty() {
        return Err(Error::Empty);
    }
    let message = M::decode(buf).map_err(Error::Protobuf)?;
    scan(buf, shape)?;
    Ok(message)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use prost_types::DescriptorProto;
    use prost_types::field_descriptor_proto::{Label, Type};

    use super::*;

    /// Messages with no required fields, or whose contents are left unchecked on purpose.
    const NOT_CHECKED: [&str; 4] = ["GameEvent", "GameEventProposalGroup", "SimulatorError", "Any"];

    fn compiled(includes: &[&str], file: &str) -> Vec<DescriptorProto> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("proto");
        let set = protox::compile([file], includes.iter().map(|dir| root.join(dir))).unwrap();
        let mut messages: Vec<_> = set.file.into_iter().flat_map(|f| f.message_type).collect();
        // `Referee.TeamInfo` and its siblings.
        let nested: Vec<_> = messages.iter().flat_map(|m| m.nested_type.clone()).collect();
        messages.extend(nested);
        messages
    }

    fn short(name: &str) -> &str {
        let name = name.rsplit('.').next().unwrap();
        name.strip_prefix("SSL_").unwrap_or(name)
    }

    fn compare(shape: &Shape, messages: &[DescriptorProto]) {
        let message = messages.iter().find(|m| short(m.name()) == short(shape.name)).expect(shape.name);
        let mut required: Vec<_> = message
            .field
            .iter()
            .filter(|f| f.label() == Label::Required)
            .map(|f| f.number() as u32)
            .collect();
        required.sort();
        assert_eq!(required, shape.required, "{}", shape.name);

        for field in message.field.iter().filter(|f| f.r#type() == Type::Message) {
            let nested = shape.nested.iter().find(|(n, _)| *n == field.number() as u32);
            match nested {
                Some((_, nested)) => {
                    assert_eq!(short(field.type_name()), short(nested.name));
                    compare(nested, messages);
                }
                None => assert!(NOT_CHECKED.contains(&short(field.type_name())), "{}", field.type_name()),
            }
        }
        assert!(shape.nested.iter().all(|(n, _)| message.field.iter().any(|f| f.number() as u32 == *n)));
    }

    #[test]
    fn shapes_match_the_proto_files() {
        let gc = ["ssl-game-controller"];
        compare(&VISION, &compiled(&gc, "vision/ssl_vision_wrapper.proto"));
        compare(&REFEREE, &compiled(&gc, "state/ssl_gc_referee_message.proto"));
        let feedback = compiled(&["ssl-simulation-protocol"], "ssl_simulation_robot_feedback.proto");
        compare(&SIM_FEEDBACK, &feedback);
    }
}
