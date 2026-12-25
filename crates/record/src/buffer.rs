//! The byte buffer that one tick or one planner job emits into.

use std::sync::Arc;

use crate::item::{HEADER, KIND_LOG, KIND_PLOT, KIND_SITE, raw_items};

/// Items that did not fit, by kind.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
#[repr(C)]
pub struct Dropped {
    pub sites: u32,
    pub draws: u32,
    pub plots: u32,
    pub logs: u32,
}

impl Dropped {
    pub(crate) fn count(&mut self, kind: u8) {
        let counter = match kind {
            KIND_SITE => &mut self.sites,
            KIND_PLOT => &mut self.plots,
            KIND_LOG => &mut self.logs,
            _ => &mut self.draws,
        };
        *counter = counter.saturating_add(1);
    }
}

/// One call site switched on or off against the default its code declares.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(C)]
pub struct Override {
    /// [`crate::item::Item::site`].
    pub site: u32,
    pub enabled: bool,
}

/// The switched call sites. Cloning shares the list, so one edit reaches every buffer
/// without a copy.
#[derive(Clone, Debug, Default)]
pub struct Filter(Option<Arc<[Override]>>);

impl Filter {
    /// When a site is listed more than once, any one of its entries may win.
    pub fn new(overrides: &[Override]) -> Self {
        let mut sorted = overrides.to_vec();
        sorted.sort_unstable_by_key(|entry| entry.site);
        Self(Some(sorted.into()))
    }

    pub(crate) fn enabled(&self, site: u32) -> Option<bool> {
        let list = self.0.as_deref()?;
        let index = list.binary_search_by_key(&site, |entry| entry.site).ok()?;
        Some(list[index].enabled)
    }
}

/// A fixed-capacity run of encoded items (see [`crate::item`]) and the filter that applies
/// while it is installed. The driver owns it: it alone allocates and frees one, also when
/// the emitting code lives in a hot-reloaded library.
#[derive(Debug)]
#[repr(C)]
pub struct Buffer {
    /// Always as long as the capacity; never resized.
    bytes: Vec<u8>,
    len: usize,
    dropped: Dropped,
    /// Which call sites are switched on or off. Takes effect at the next install.
    pub filter: Filter,
}

impl Buffer {
    pub fn new(capacity: usize) -> Self {
        Self { bytes: vec![0; capacity], ..Self::EMPTY }
    }

    /// Holds no memory; stands in for a buffer that is installed elsewhere.
    pub(crate) const EMPTY: Self = Self {
        bytes: Vec::new(),
        len: 0,
        dropped: Dropped { sites: 0, draws: 0, plots: 0, logs: 0 },
        filter: Filter(None),
    };

    /// The encoded items, ready to be recorded or decoded.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }

    pub fn dropped(&self) -> Dropped {
        self.dropped
    }

    /// Forgets the items and the drop counts; keeps the memory and the filter.
    pub fn clear(&mut self) {
        self.len = 0;
        self.dropped = Dropped::default();
    }

    /// Appends the items and drop counts of `other`. When they do not all fit, the leading
    /// ones that do are kept and the rest are counted as dropped.
    pub fn append(&mut self, other: &Buffer) {
        let bytes = other.as_bytes();
        let mut take = bytes.len();
        if take > self.bytes.len() - self.len {
            let room = self.bytes.len() - self.len;
            take = 0;
            for item in raw_items(bytes) {
                // Once one item is left out so are all later ones: they may need its
                // call-site description.
                let end = item.start + item.bytes.len();
                if end <= room {
                    take = end;
                } else {
                    self.dropped.count(item.kind);
                }
            }
        }
        self.bytes[self.len..self.len + take].copy_from_slice(&bytes[..take]);
        self.len += take;

        let (total, more) = (&mut self.dropped, other.dropped);
        total.sites = total.sites.saturating_add(more.sites);
        total.draws = total.draws.saturating_add(more.draws);
        total.plots = total.plots.saturating_add(more.plots);
        total.logs = total.logs.saturating_add(more.logs);
    }

    /// Appends one item whose payload `write` fills in, or counts it as dropped. `write` runs
    /// either way. Nothing is visible until the payload is complete, so a panic in `write`
    /// leaves no partial item.
    #[inline]
    pub(crate) fn push(&mut self, kind: u8, aux: u8, site: u32, write: impl FnOnce(&mut Writer<'_>)) -> bool {
        let (header, room) = match self.bytes[self.len..].split_first_chunk_mut::<HEADER>() {
            Some((header, room)) => (Some(header), room),
            None => (None, &mut [][..]),
        };
        let mut writer = Writer { room, at: 0, overflow: false };
        write(&mut writer);
        if let (Some(header), false, Ok(size)) = (header, writer.overflow, u16::try_from(writer.at)) {
            let [size_0, size_1] = size.to_le_bytes();
            let [site_0, site_1, site_2, site_3] = site.to_le_bytes();
            *header = [kind, aux, size_0, size_1, site_0, site_1, site_2, site_3];
            self.len += HEADER + size as usize;
            return true;
        }
        self.dropped.count(kind);
        false
    }

    pub(crate) fn count_dropped(&mut self, kind: u8) {
        self.dropped.count(kind);
    }
}

/// Appends to the free part of a buffer. After the first write that does not fit it ignores
/// the others, and the item is dropped.
pub(crate) struct Writer<'a> {
    room: &'a mut [u8],
    at: usize,
    overflow: bool,
}

impl Writer<'_> {
    #[inline]
    pub(crate) fn bytes(&mut self, bytes: &[u8]) {
        match self.room.get_mut(self.at..self.at + bytes.len()) {
            Some(slot) if !self.overflow => {
                slot.copy_from_slice(bytes);
                self.at += bytes.len();
            }
            _ => self.overflow = true,
        }
    }

    #[inline]
    pub(crate) fn floats<const N: usize>(&mut self, values: [f32; N]) {
        self.bytes(values.map(f32::to_le_bytes).as_flattened());
    }
}
