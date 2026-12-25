//! The thread-local that `draw`, `plot!` and `log` write to.
//!
//! The driver installs a [`Buffer`] around each tick and each planner job. This is the one
//! piece of ambient state in the code base; it is allowed because module code can only
//! write to it. With nothing installed every call does nothing.
//!
//! # Hot reload
//!
//! A reloaded library has its own copy of this crate and so its own thread-local. The host
//! passes `&mut Buffer` and [`Context`] to the library's entry function, which calls
//! [`install`] on its side. The buffer's memory moves into the library's thread-local and
//! back out when the guard drops, so the library never frees it, and nothing in the buffer
//! or the context points into code or static data.
//!
//! # Call sites
//!
//! A call site is known by the address of its `&'static Location`, which costs nothing to
//! get. A small per-thread table maps that address to the site id, so the path is hashed
//! once per thread, and remembers under which install the site was last described and
//! whether it is switched on.

use core::marker::PhantomData;
use core::panic::Location;
use std::cell::RefCell;

use base::{TeamColor, Timestamp};

use crate::buffer::{Buffer, Writer};
use crate::color::Style;
use crate::item::{KIND_LOG, KIND_PLOT, KIND_POLYLINE, KIND_SITE, Shape, SiteKind, write_style};

/// What the emitted items belong to. The driver also stores it with the tick; the items
/// themselves do not repeat it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(C)]
pub struct Context {
    /// The driver's number for the module.
    pub module: u8,
    pub team: Option<TeamColor>,
    pub tick: u64,
    pub time: Timestamp,
    /// The module sees the world turned half a turn around the field centre, as the soccer
    /// AI does when its team attacks -x. Draws are turned back as they are emitted, so a
    /// recording is always in world coordinates. Plots and logs are left as the module
    /// wrote them.
    pub mirror: bool,
}

struct Installed {
    buffer: Buffer,
    mirror: bool,
    /// Differs for every install on this thread; 0 means nothing is installed.
    generation: u32,
}

const NOTHING: u32 = 0;

#[derive(Clone, Copy)]
struct Seen {
    /// Address of the `Location`, 0 for a free slot.
    location: usize,
    site: u32,
    /// The install it was described under, times two, plus one if it is switched on.
    state: u32,
}

const SLOTS: usize = 1024;
const PROBES: usize = 4;

struct Sink {
    installed: Installed,
    generations: u32,
    seen: [Seen; SLOTS],
}

thread_local! {
    static SINK: RefCell<Sink> = const {
        RefCell::new(Sink {
            installed: Installed { buffer: Buffer::EMPTY, mirror: false, generation: NOTHING },
            generations: 0,
            seen: [Seen { location: 0, site: 0, state: 0 }; SLOTS],
        })
    };
}

/// Makes this thread emit into `buffer` until the guard drops, then restores what was
/// installed before. Guards must drop in the reverse order of their installs, which is what
/// happens to local variables.
pub fn install(buffer: &mut Buffer, ctx: Context) -> Guard<'_> {
    let outer = SINK.with_borrow_mut(|sink| {
        // 31 bits, because `Seen::state` keeps one for the switch.
        sink.generations = (sink.generations % (u32::MAX >> 1)) + 1;
        let installed = Installed {
            buffer: core::mem::replace(buffer, Buffer::EMPTY),
            mirror: ctx.mirror,
            generation: sink.generations,
        };
        core::mem::replace(&mut sink.installed, installed)
    });
    Guard { buffer, outer: Some(outer), _not_send: PhantomData }
}

/// Keeps a buffer installed; see [`install`].
#[must_use = "the buffer is uninstalled as soon as the guard drops"]
pub struct Guard<'a> {
    buffer: &'a mut Buffer,
    outer: Option<Installed>,
    /// The guard belongs to the thread whose sink it changed.
    _not_send: PhantomData<*const ()>,
}

impl Drop for Guard<'_> {
    fn drop(&mut self) {
        if let Some(outer) = self.outer.take() {
            let installed = SINK.with_borrow_mut(|sink| core::mem::replace(&mut sink.installed, outer));
            *self.buffer = installed.buffer;
        }
    }
}

/// Runs `emit` when the layer called `name` is switched on. Layers are off by default: use
/// one for detail that is only wanted when looking into something, such as every obstacle
/// of the planner.
///
/// While it is off nothing in `emit` runs, so the work of preparing its draws belongs
/// inside. It is an `Fn` so that switching a layer on cannot change what the module
/// computes. Pass a literal name: a call site is described with the first name it uses.
#[inline]
#[track_caller]
pub fn layer(name: &'static str, emit: impl Fn()) {
    if site(SiteKind::Layer, name).is_some() {
        emit();
    }
}

/// The id of the calling site if it should emit now.
#[inline]
#[track_caller]
pub(crate) fn site(kind: SiteKind, name: &'static str) -> Option<u32> {
    let location = Location::caller();
    with(|sink| sink.site(location, kind, name)).flatten()
}

/// Appends a plot or log item for a site that [`site`] returned.
pub(crate) fn push(kind: u8, aux: u8, site: u32, write: impl FnOnce(&mut Writer<'_>)) {
    with(|sink| sink.installed.buffer.push(kind, aux, site, write));
}

#[inline]
#[track_caller]
pub(crate) fn draw(style: Style, shape: Shape<'_>) {
    let location = Location::caller();
    with(|sink| {
        if let Some(site) = sink.site(location, SiteKind::Draw, "") {
            sink.push_shape(site, style, shape);
        }
    });
}

/// Appends a shape for a site that [`site`] returned.
pub(crate) fn push_shape(site: u32, style: Style, shape: Shape<'_>) {
    with(|sink| sink.push_shape(site, style, shape));
}

/// `points` runs only when the site is on.
#[inline]
#[track_caller]
pub(crate) fn draw_polyline(style: Style, points: impl IntoIterator<Item = base::Vec2>) {
    let location = Location::caller();
    with(|sink| {
        if let Some(site) = sink.site(location, SiteKind::Draw, "") {
            let sign = if sink.installed.mirror { -1.0 } else { 1.0 };
            sink.installed.buffer.push(KIND_POLYLINE, 0, site, |out| {
                write_style(out, style);
                for point in points {
                    out.floats((point * sign).to_array());
                    if out.overflow {
                        break;
                    }
                }
            });
        }
    });
}

/// `None` when code that is itself running inside an emit call (a polyline's iterator) tries
/// to emit, and while the thread is shutting down.
#[inline]
fn with<R>(f: impl FnOnce(&mut Sink) -> R) -> Option<R> {
    SINK.try_with(|sink| sink.try_borrow_mut().ok().map(|mut sink| f(&mut sink))).ok().flatten()
}

impl Sink {
    #[inline]
    fn push_shape(&mut self, site: u32, style: Style, shape: Shape<'_>) {
        let shape = if self.installed.mirror { shape.turned() } else { shape };
        let (kind, aux) = shape.kind();
        self.installed.buffer.push(kind, aux, site, |out| {
            write_style(out, style);
            shape.write(out);
        });
    }

    #[inline]
    fn site(&mut self, location: &'static Location<'static>, kind: SiteKind, name: &str) -> Option<u32> {
        let generation = self.installed.generation;
        if generation == NOTHING {
            return None;
        }
        let address = core::ptr::from_ref(location).addr();
        let seen = &self.seen[home_slot(address)];
        if seen.location == address && seen.state >> 1 == generation {
            return (seen.state & 1 == 1).then_some(seen.site);
        }
        self.look_up(location, kind, name)
    }

    /// The first use of a site under this install, or a site outside its home slot.
    #[cold]
    fn look_up(&mut self, location: &'static Location<'static>, kind: SiteKind, name: &str) -> Option<u32> {
        let generation = self.installed.generation;
        let address = core::ptr::from_ref(location).addr();
        let home = home_slot(address);
        // Falls back to evicting the home slot when all probed slots hold other sites. That
        // site is then only hashed and described again.
        let slot = (0..PROBES)
            .map(|probe| (home + probe) % SLOTS)
            .find(|&slot| matches!(self.seen[slot].location, held if held == address || held == 0))
            .unwrap_or(home);
        let seen = self.seen[slot];
        let known = seen.location == address;
        if known && seen.state >> 1 == generation {
            return (seen.state & 1 == 1).then_some(seen.site);
        }

        let site = if known { seen.site } else { site_id(location) };
        let buffer = &mut self.installed.buffer;
        let enabled = buffer.filter.enabled(site).unwrap_or(kind.on_by_default());
        let described = buffer.push(KIND_SITE, kind.to_byte(), site, |out| {
            out.bytes(&location.line().to_le_bytes());
            out.bytes(&u16::try_from(location.column()).unwrap_or(u16::MAX).to_le_bytes());
            out.bytes(&(name.len() as u16).to_le_bytes());
            out.bytes(name.as_bytes());
            for (index, part) in location.file().split('\\').enumerate() {
                if index > 0 {
                    out.bytes(b"/");
                }
                out.bytes(part.as_bytes());
            }
        });
        // An item without its description means nothing to a reader, so without room for
        // the description the item is dropped too, and the next call tries again.
        let state = if described { generation << 1 | enabled as u32 } else { 0 };
        self.seen[slot] = Seen { location: address, site, state };
        if !described && enabled {
            match kind {
                SiteKind::Layer => {}
                SiteKind::Draw => self.installed.buffer.count_dropped(KIND_POLYLINE),
                SiteKind::Plot => self.installed.buffer.count_dropped(KIND_PLOT),
                SiteKind::Log(_) => self.installed.buffer.count_dropped(KIND_LOG),
            }
        }
        (described && enabled).then_some(site)
    }
}

/// Fibonacci hashing: `Location`s lie next to each other in memory.
#[inline]
fn home_slot(address: usize) -> usize {
    const { assert!(SLOTS == 1 << 10) };
    ((address as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> (64 - 10)) as usize
}

/// FNV-1a over the file (with forward slashes), line and column, folded to 32 bits. It does
/// not depend on the build or the platform, so a viewer's switches survive a reload.
fn site_id(location: &Location<'_>) -> u32 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    let mut mix = |byte: u8| hash = (hash ^ byte as u64).wrapping_mul(0x0000_0100_0000_01b3);
    location.file().bytes().for_each(|byte| mix(if byte == b'\\' { b'/' } else { byte }));
    location.line().to_le_bytes().into_iter().for_each(&mut mix);
    location.column().to_le_bytes().into_iter().for_each(&mut mix);
    (hash ^ (hash >> 32)) as u32
}
