//! SSL-Vision packets: camera detections and field geometry.

pub use crate::generated::vision::*;
use crate::{Error, check};

/// Decodes a vision datagram. An unknown packet source or field shape type becomes `None`, as the
/// protobuf specification asks for optional fields.
///
/// Values are not checked: a coordinate can still be NaN.
pub fn decode(buf: &[u8]) -> Result<WrapperPacket, Error> {
    let mut packet: WrapperPacket = check::decode(buf, &check::VISION)?;
    packet.source = packet.source.filter(|&s| Source::is_valid(s));
    if let Some(geometry) = &mut packet.geometry {
        let lines = geometry.field.field_lines.iter_mut().map(|l| &mut l.r#type);
        let arcs = geometry.field.field_arcs.iter_mut().map(|a| &mut a.r#type);
        for shape in lines.chain(arcs) {
            *shape = shape.filter(|&s| FieldShapeType::is_valid(s));
        }
    }
    Ok(packet)
}
