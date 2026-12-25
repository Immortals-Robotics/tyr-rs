//! The simulator without sockets: one step that hands out the vision packets as the bytes a
//! receiver would get from the network.
//!
//! A driver that feeds these to the code that reads the real cameras runs one path for a live
//! match and a simulated one, and a recording of either replays the same way.

use base::Timestamp;
use prost::Message as _;
use sim::adapter::{self, Input, Link, Output, Sim};

use crate::convert;

/// The vision packets of one step, oldest first. Reuse one value across steps: it keeps its
/// memory.
#[derive(Clone, Debug, Default)]
pub struct Datagrams {
    bytes: Vec<u8>,
    /// When each packet arrives, and where it ends in `bytes`.
    ends: Vec<(Timestamp, usize)>,
}

impl Datagrams {
    /// Forgets the packets and keeps the memory. [`step`] does this itself.
    pub fn clear(&mut self) {
        self.bytes.clear();
        self.ends.clear();
    }

    /// The number of packets.
    pub fn len(&self) -> usize {
        self.ends.len()
    }

    /// Whether the step sent no packet, as most steps shorter than a camera frame do.
    pub fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }

    /// Each packet with the stack time at which a receiver would have had it: an encoded
    /// `SSL_WrapperPacket` with one camera's detections, and the geometry when it is due.
    pub fn iter(&self) -> impl Iterator<Item = (Timestamp, &[u8])> {
        let starts = core::iter::once(0).chain(self.ends.iter().map(|&(_, end)| end));
        self.ends.iter().zip(starts).map(|(&(arrival, end), start)| (arrival, &self.bytes[start..end]))
    }
}

/// [`adapter::step`] with the cameras' output as packets in `vision` instead of frames in
/// `out`: `out.frames` and `out.geometry` stay empty. The geometry comes with a packet of the
/// first camera about once a second, as the cameras' own software sends it.
///
/// The packets are what the simulator sends over UDP, byte for byte.
pub fn step(sim: &mut Sim, input: &Input<'_>, link: &Link, out: &mut Output, vision: &mut Datagrams) {
    vision.clear();
    adapter::step_raw(sim, input, link, out, |output, arrival| {
        let packet = convert::vision_output_to_packet(output);
        packet.encode(&mut vision.bytes).expect("a vector grows as needed");
        vision.ends.push((arrival, vision.bytes.len()));
    });
}
