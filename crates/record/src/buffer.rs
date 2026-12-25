//! The byte buffer that one tick or one planner job emits into.

use std::sync::Arc;

use crate::item::{HEADER, KIND_LOG, KIND_PLOT, KIND_SITE, raw_items};

/// Items that did not fit, by kind.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
#[repr(C)]
pub struct Dropped {
    pub draws: u32,
    pub plots: u32,
    pub logs: u32,
}

impl Dropped {
    pub(crate) fn count(&mut self, kind: u8) {
        let counter = match kind {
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

/// Room for the descriptions of a thousand sites or so.
const SITE_BYTES: usize = 64 << 10;

/// A fixed-capacity run of encoded items; see [`crate::item`].
#[derive(Debug)]
#[repr(C)]
struct Run {
    /// Always as long as the capacity; never resized.
    bytes: Vec<u8>,
    len: usize,
}

/// What one tick or planner job emitted, and the filter that applies while it is installed.
/// The driver owns it: it alone allocates and frees one, also when the emitting code lives in
/// a hot-reloaded library.
///
/// It has two parts. The items are those of one tick, and [`Self::clear`] makes room for the
/// next. The descriptions of call sites are written only once per thread, so they stay until
/// they have been handed on, by [`crate::recorder::Producer::tick`], by [`Self::append`] or,
/// in a driver that does not record, by [`Self::forget_sites`].
#[derive(Debug)]
#[repr(C)]
pub struct Buffer {
    items: Run,
    sites: Run,
    dropped: Dropped,
    /// Which call sites are switched on or off. Takes effect at the next install.
    pub filter: Filter,
    /// The number of the recording that the descriptions go to, the same for all buffers of a
    /// thread: [`crate::recorder::Producer::session`], or 0 without a recording. Change it when
    /// a new recording starts: the thread then describes its sites again. Takes effect at the
    /// next install.
    pub session: u32,
}

impl Run {
    const EMPTY: Self = Self { bytes: Vec::new(), len: 0 };

    fn new(capacity: usize) -> Self {
        Self { bytes: vec![0; capacity], len: 0 }
    }

    fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }

    /// Appends the leading items of `other` that fit and returns how many bytes that was.
    fn append(&mut self, other: &Self) -> usize {
        let take = leading_items(other.as_bytes(), self.bytes.len() - self.len);
        self.bytes[self.len..self.len + take].copy_from_slice(&other.bytes[..take]);
        self.len += take;
        take
    }

    fn remove_front(&mut self, bytes: usize) {
        self.bytes.copy_within(bytes..self.len, 0);
        self.len -= bytes;
    }

    /// Appends one item whose payload `write` fills in; false when it does not fit. `write`
    /// runs either way. Nothing is visible until the payload is complete, so a panic in
    /// `write` leaves no partial item.
    #[inline]
    fn push(&mut self, kind: u8, aux: u8, site: u32, write: impl FnOnce(&mut Writer<'_>)) -> bool {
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
        false
    }
}

/// Bytes of the whole items at the start of a run that fit in `room` bytes.
pub(crate) fn leading_items(run: &[u8], room: usize) -> usize {
    if run.len() <= room {
        return run.len();
    }
    raw_items(run)
        .map(|item| item.start + item.bytes.len())
        .take_while(|end| *end <= room)
        .last()
        .unwrap_or(0)
}

impl Buffer {
    /// `capacity` is the most bytes of items that one tick can have.
    pub fn new(capacity: usize) -> Self {
        Self { items: Run::new(capacity), sites: Run::new(SITE_BYTES), ..Self::EMPTY }
    }

    /// Holds no memory; stands in for a buffer that is installed elsewhere.
    pub(crate) const EMPTY: Self = Self {
        items: Run::EMPTY,
        sites: Run::EMPTY,
        dropped: Dropped { draws: 0, plots: 0, logs: 0 },
        filter: Filter(None),
        session: 0,
    };

    /// The encoded items of this tick, ready to be recorded or decoded.
    pub fn as_bytes(&self) -> &[u8] {
        self.items.as_bytes()
    }

    /// The encoded descriptions of call sites that were not handed on yet, for
    /// [`crate::item::Sites::add`].
    pub fn sites(&self) -> &[u8] {
        self.sites.as_bytes()
    }

    pub fn dropped(&self) -> Dropped {
        self.dropped
    }

    /// Forgets the items and the drop counts; keeps the memory, the filter and the descriptions
    /// that were not handed on yet.
    pub fn clear(&mut self) {
        self.items.len = 0;
        self.dropped = Dropped::default();
    }

    /// Forgets the descriptions. For a driver that does not record: it has either no use for
    /// them or added them to its own [`crate::item::Sites`].
    pub fn forget_sites(&mut self) {
        self.sites.len = 0;
    }

    /// Drops descriptions that went elsewhere from the front.
    pub(crate) fn remove_sites(&mut self, bytes: usize) {
        self.sites.remove_front(bytes);
    }

    /// Appends the items and drop counts of `other` and moves its descriptions here. When the
    /// items do not all fit, the leading ones that do are kept and the rest are counted as
    /// dropped. Descriptions that do not fit stay in `other` for the next time.
    pub fn append(&mut self, other: &mut Buffer) {
        let taken = self.items.append(&other.items);
        for item in raw_items(&other.as_bytes()[taken..]) {
            self.dropped.count(item.kind);
        }
        let (total, more) = (&mut self.dropped, other.dropped);
        total.draws = total.draws.saturating_add(more.draws);
        total.plots = total.plots.saturating_add(more.plots);
        total.logs = total.logs.saturating_add(more.logs);

        let taken = self.sites.append(&other.sites);
        other.sites.remove_front(taken);
    }

    /// Appends one item whose payload `write` fills in, or counts it as dropped. `write` runs
    /// either way.
    #[inline]
    pub(crate) fn push(&mut self, kind: u8, aux: u8, site: u32, write: impl FnOnce(&mut Writer<'_>)) {
        if !self.items.push(kind, aux, site, write) {
            self.dropped.count(kind);
        }
    }

    /// Adds the description of a site; false when there is no room for it now.
    pub(crate) fn describe(&mut self, aux: u8, site: u32, write: impl FnOnce(&mut Writer<'_>)) -> bool {
        self.sites.push(KIND_SITE, aux, site, write)
    }
}

/// Appends to the free part of a run. After the first write that does not fit it ignores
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
