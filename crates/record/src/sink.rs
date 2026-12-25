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
//! What a viewer lists and switches is a site: a file, a [`SiteKind`] and a name. The name of
//! a log is its format string, of a plot or layer the name it is given, and of a draw the
//! layers around it and its shape, as in `candidates/circle`. The site id is a hash of the
//! three. It does not depend on the line, the build or the platform, so a viewer's switches
//! survive a reload that moved the code. The price is that calls in one file with the same
//! kind and name are one site, with one switch: all circles outside of any layer, for
//! example. Put draws into layers, or into files of their own, to tell them apart.
//!
//! The thread keeps a small table from what is free to know at a call (the addresses of its
//! `&'static Location` and of its name, and the layer it is in) to the site id, so the text
//! is hashed once per thread. The table also remembers whether the site is switched on, which
//! is looked up once per install.
//!
//! The first use on a thread writes a description of the site into a part of the buffer of its
//! own (see [`Buffer::sites`]), and the items of a tick carry only the site id. A reloaded
//! library starts with an empty table, so it describes its sites anew, wherever they are now.
//!
//! # Purity
//!
//! What is passed to an emit call must be free of side effects: the arguments of `log` and
//! `plot!`, the text and points of `draw`, the body of a [`layer`]. They run only while the
//! site is on, so a side effect would let a viewer's filter change what a module computes.

use core::marker::PhantomData;
use core::panic::Location;
use std::cell::RefCell;

use base::{TeamColor, Timestamp};

use crate::buffer::{Buffer, Writer};
use crate::color::Style;
use crate::item::{KIND_POLYLINE, Shape, SiteKind, write_style};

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
    layers: Layers,
    /// Differs for every install on this thread; 0 means nothing is installed.
    generation: u32,
}

const NOTHING: u32 = 0;

/// The layers that the code now emitting is inside of. A planner job starts without any, also
/// when it runs on the thread that fans the jobs out.
#[derive(Clone, Copy)]
struct Layers {
    /// Outermost first; deeper ones do not become part of a site's name.
    names: [&'static str; 4],
    depth: usize,
    /// Site id of the innermost one, 0 outside of any.
    innermost: u32,
}

impl Layers {
    const NONE: Self = Self { names: [""; 4], depth: 0, innermost: 0 };

    /// The name of a site in pieces.
    fn site_name<'a>(&'a self, kind: SiteKind, name: &'a str) -> impl Iterator<Item = &'a str> {
        let depth = if kind.is_in_layers() { self.depth.min(self.names.len()) } else { 0 };
        self.names[..depth].iter().flat_map(|layer| [layer, "/"]).chain([name])
    }
}

/// What tells call sites apart at no cost. One `Location` can stand for many: everything in
/// one macro invocation, or in one `#[track_caller]` function.
#[derive(Clone, Copy, PartialEq)]
struct Key {
    /// Address of the `Location`, 0 for a free slot.
    location: usize,
    /// Address of the name, with the kind and the length in the top bits, which no address
    /// uses.
    name: u64,
    /// [`Layers::innermost`] where that is part of the name.
    layer: u32,
}

#[derive(Clone, Copy)]
struct Seen {
    key: Key,
    site: u32,
    /// The install it was last used under, times two, plus one if it is switched on.
    state: u32,
    /// The [`Buffer::session`] it was described for.
    described: Option<u32>,
}

const SLOTS: usize = 2048;
const PROBES: usize = 8;

/// Proof that a site is on. It says nothing else, because the caller is module code.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct Token(u32);

struct Sink {
    installed: Installed,
    generations: u32,
    seen: [Seen; SLOTS],
}

thread_local! {
    static SINK: RefCell<Sink> = const {
        RefCell::new(Sink {
            installed: Installed {
                buffer: Buffer::EMPTY,
                mirror: false,
                layers: Layers::NONE,
                generation: NOTHING,
            },
            generations: 0,
            seen: [Seen { key: Key { location: 0, name: 0, layer: 0 }, site: 0, state: 0, described: None }; SLOTS],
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
            layers: Layers::NONE,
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
/// computes. The name becomes part of the names of the draws and layers in it.
#[inline]
#[track_caller]
pub fn layer(name: &'static str, emit: impl Fn()) {
    let location = Location::caller();
    let Some(outer) = with(|sink| sink.enter_layer(location, name)).flatten() else { return };
    let _leave = LeaveLayer(outer);
    emit();
}

/// Also when the body panics.
struct LeaveLayer(Layers);

impl Drop for LeaveLayer {
    fn drop(&mut self) {
        with(|sink| sink.installed.layers = self.0);
    }
}

/// `Some` if the calling site should emit now.
#[inline]
#[track_caller]
pub(crate) fn site(kind: SiteKind, name: &'static str) -> Option<Token> {
    let location = Location::caller();
    with(|sink| sink.site(location, kind, name)).flatten()
}

/// Appends a plot or log item for a site that [`site`] returned.
pub(crate) fn push(kind: u8, aux: u8, site: Token, write: impl FnOnce(&mut Writer<'_>)) {
    with(|sink| sink.installed.buffer.push(kind, aux, site.0, write));
}

#[inline]
#[track_caller]
pub(crate) fn draw(name: &'static str, style: Style, shape: Shape<'_>) {
    let location = Location::caller();
    with(|sink| {
        if let Some(site) = sink.site(location, SiteKind::Draw, name) {
            sink.push_shape(site, style, shape);
        }
    });
}

/// Appends a shape for a site that [`site`] returned.
pub(crate) fn push_shape(site: Token, style: Style, shape: Shape<'_>) {
    with(|sink| sink.push_shape(site, style, shape));
}

/// `points` runs only when the site is on, and then to its end, whatever the buffer has room for.
#[inline]
#[track_caller]
pub(crate) fn draw_polyline(name: &'static str, style: Style, points: impl IntoIterator<Item = base::Vec2>) {
    let location = Location::caller();
    with(|sink| {
        if let Some(site) = sink.site(location, SiteKind::Draw, name) {
            let sign = if sink.installed.mirror { -1.0 } else { 1.0 };
            sink.installed.buffer.push(KIND_POLYLINE, 0, site.0, |out| {
                write_style(out, style);
                for point in points {
                    out.floats((point * sign).to_array());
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
    fn push_shape(&mut self, site: Token, style: Style, shape: Shape<'_>) {
        let shape = if self.installed.mirror { shape.turned() } else { shape };
        let (kind, aux) = shape.kind();
        self.installed.buffer.push(kind, aux, site.0, |out| {
            write_style(out, style);
            shape.write(out);
        });
    }

    /// Returns the layers to go back to at the end of this one, or `None` when it is off.
    fn enter_layer(&mut self, location: &'static Location<'static>, name: &'static str) -> Option<Layers> {
        let site = self.site(location, SiteKind::Layer, name)?;
        let outer = self.installed.layers;
        let layers = &mut self.installed.layers;
        if let Some(slot) = layers.names.get_mut(layers.depth) {
            *slot = name;
        }
        layers.depth += 1;
        layers.innermost = site.0;
        Some(outer)
    }

    #[inline]
    fn site(
        &mut self,
        location: &'static Location<'static>,
        kind: SiteKind,
        name: &'static str,
    ) -> Option<Token> {
        let generation = self.installed.generation;
        if generation == NOTHING {
            return None;
        }
        let key = Key {
            location: core::ptr::from_ref(location).addr(),
            name: name.as_ptr().addr() as u64
                ^ (kind.to_byte() as u64) << 56
                ^ (name.len() as u64 & 0xff) << 48,
            layer: if kind.is_in_layers() { self.installed.layers.innermost } else { 0 },
        };
        let seen = &self.seen[key.home_slot()];
        if seen.key == key && seen.state >> 1 == generation {
            return (seen.state & 1 == 1).then_some(Token(seen.site));
        }
        self.look_up(key, location, kind, name)
    }

    /// The first use of a site under this install, or a site outside its home slot.
    #[cold]
    fn look_up(
        &mut self,
        key: Key,
        location: &'static Location<'static>,
        kind: SiteKind,
        name: &str,
    ) -> Option<Token> {
        let Installed { generation, ref mut buffer, ref layers, .. } = self.installed;
        let home = key.home_slot();
        // Falls back to evicting the home slot when all probed slots hold other sites. That
        // site is then only hashed and described again.
        let slot = (0..PROBES)
            .map(|probe| (home + probe) % SLOTS)
            .find(|&slot| self.seen[slot].key == key || self.seen[slot].key.location == 0)
            .unwrap_or(home);
        let seen = self.seen[slot];
        let known = seen.key == key;
        if known && seen.state >> 1 == generation {
            return (seen.state & 1 == 1).then_some(Token(seen.site));
        }

        let name = || layers.site_name(kind, name);
        let site = if known { seen.site } else { site_id(location.file(), kind, name()) };
        let enabled = buffer.filter.enabled(site).unwrap_or(kind.on_by_default());
        let session = Some(buffer.session);
        // Without room for the description its items are still good: it is tried again at every
        // install, and a reader takes descriptions in any order.
        let described = known && seen.described == session
            || buffer.describe(kind.to_byte(), site, |out| {
                out.bytes(&location.line().to_le_bytes());
                out.bytes(&u16::try_from(location.column()).unwrap_or(u16::MAX).to_le_bytes());
                out.bytes(&(name().map(str::len).sum::<usize>() as u16).to_le_bytes());
                name().for_each(|part| out.bytes(part.as_bytes()));
                for (index, part) in location.file().split('\\').enumerate() {
                    if index > 0 {
                        out.bytes(b"/");
                    }
                    out.bytes(part.as_bytes());
                }
            });
        self.seen[slot] = Seen {
            key,
            site,
            state: generation << 1 | enabled as u32,
            described: if described { session } else { None },
        };
        enabled.then_some(Token(site))
    }
}

impl Key {
    /// Fibonacci hashing: `Location`s and names lie next to each other in memory.
    #[inline]
    fn home_slot(&self) -> usize {
        const { assert!(SLOTS == 1 << 11) };
        let mixed = self.location as u64 ^ self.name.rotate_left(20) ^ self.layer as u64;
        (mixed.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> (64 - 11)) as usize
    }
}

/// FNV-1a over the file (with forward slashes), the kind and the name, folded to 32 bits. Two
/// of 500 sites share an id with a chance of 3 in 100 000; they then also share their switch.
fn site_id<'a>(file: &str, kind: SiteKind, name: impl Iterator<Item = &'a str>) -> u32 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    let mut mix = |byte: u8| hash = (hash ^ byte as u64).wrapping_mul(0x0000_0100_0000_01b3);
    file.bytes().for_each(|byte| mix(if byte == b'\\' { b'/' } else { byte }));
    mix(kind.to_byte());
    name.flat_map(str::bytes).for_each(mix);
    (hash ^ (hash >> 32)) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The values are part of the contract: a viewer's saved switches refer to them.
    #[test]
    fn a_site_id_is_the_same_on_every_platform_and_whatever_the_line() {
        let id = |file, kind, name| site_id(file, kind, [name].into_iter());
        let circle = id("crates/soccer/src/assign.rs", SiteKind::Draw, "circle");
        assert_eq!(circle, id("crates\\soccer\\src\\assign.rs", SiteKind::Draw, "circle"));
        assert_eq!(circle, 0xcee3_613e);
        assert_ne!(circle, id("crates/soccer/src/assign.rs", SiteKind::Plot, "circle"));
        assert_ne!(circle, id("crates/soccer/src/assign.rs", SiteKind::Draw, "arc"));
        assert_ne!(circle, id("crates/soccer/src/roles.rs", SiteKind::Draw, "circle"));
    }
}
