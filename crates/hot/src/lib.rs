//! The AI behind a table of functions, so that a running stack can go on with a newly built one.
//!
//! The `soccer-hot` crate builds soccer and nav as a dynamic library that [`export!`]s one
//! function, which gives a [`Table`]. A stack with the `hot-reload` feature starts with the table
//! of the code it was built with, [`linked`], and changes to the one of the library between two
//! ticks when the library is built again: [`Ai::play_with`]. A match build has none of this. It
//! calls `soccer::tick`.
//!
//! What both sides have to agree on is the *interface*: the compiler, the types of everything that
//! goes in and out, and the code that works on the same memory on both sides (the job pool, the debug
//! buffer and the containers). Each table has hashes of that, and a library with another interface is
//! [refused](Table::check): the stack has to be restarted for it. The AI's state is not part of the
//! interface. The host owns its memory without knowing the type, and when the type is another one
//! than before, the AI starts afresh, as it does when the teams change sides.
//!
//! A library has its own copy of everything it links, std too. So the debug buffer is installed and
//! panics are caught on its side of the table. It is never unloaded, because threads of the host
//! may still have thread-locals of it.

#![allow(unsafe_code)]

use std::mem::MaybeUninit;
use std::sync::OnceLock;

use base::containers::FixedStr;
use base::hash::Fnv;
use base::ids::TeamColor;
use base::msg::shell::Override;
use base::msg::{Feedback, Manual, TickInfo, WorldFrame};
use base::schema::{Record, TypeDesc, layout_hash, state_hash};
use base::time::Timestamp;
use guard::Panic;
use jobs::Jobs;
use record::buffer::Buffer;
use record::reader::Message;
use record::sink::{Context, install};

/// An AI to make a table of. There is one, and variants of it in tests.
pub trait Code {
    /// Everything it remembers.
    type State: Record;

    /// The state that a team starts with.
    fn start(seed: u64) -> Self::State;

    fn tick(
        state: &mut Self::State,
        input: &soccer::Input<'_>,
        cfg: &soccer::Config,
        jobs: &mut Jobs,
        out: &mut soccer::Output,
    );
}

/// The AI that plays matches.
pub struct Soccer;

impl Code for Soccer {
    type State = soccer::State;

    fn start(seed: u64) -> soccer::State {
        soccer::State::new(seed)
    }

    fn tick(
        state: &mut soccer::State,
        input: &soccer::Input<'_>,
        cfg: &soccer::Config,
        jobs: &mut Jobs,
        out: &mut soccer::Output,
    ) {
        soccer::tick(state, input, cfg, jobs, out);
    }
}

/// What each hash of an interface stands for, as a person is told when it differs.
pub const PARTS: [&str; 4] = [
    "the compiler, or code that the stack and the AI share",
    "what the AI is given",
    "what the AI gives back",
    "the configuration of the AI",
];

/// The first covers this file, and with it the layout of [`Table`] and [`Call`].
fn interface() -> [u64; PARTS.len()] {
    let mut shared = Fnv::new();
    shared.write(env!("TYR_RUSTC").as_bytes());
    for source in [
        &include_bytes!("lib.rs")[..],
        include_bytes!("../../jobs/src/pool.rs"),
        // The host records what the library has written into the buffer.
        include_bytes!("../../record/src/buffer.rs"),
        include_bytes!("../../record/src/color.rs"),
        include_bytes!("../../record/src/item.rs"),
        include_bytes!("../../record/src/sink.rs"),
        // `state_hash` does not see the order of the fields in these.
        include_bytes!("../../base/src/containers.rs"),
        include_bytes!("../../base/src/rng.rs"),
        // `TypeDesc`, which the host records the state by.
        include_bytes!("../../base/src/schema.rs"),
    ] {
        shared.write(source);
    }
    shared.write(&state_hash::<Override>().to_le_bytes());

    let mut given = Fnv::new();
    for hash in [
        state_hash::<TickInfo>(),
        state_hash::<WorldFrame>(),
        state_hash::<Option<Timestamp>>(),
        state_hash::<Option<TeamColor>>(),
        state_hash::<Feedback>(),
        state_hash::<Manual>(),
    ] {
        given.write(&hash.to_le_bytes());
    }

    let mut cfg = Fnv::new();
    cfg.write(&size_of::<soccer::Config>().to_le_bytes());
    cfg.write(&align_of::<soccer::Config>().to_le_bytes());
    for entry in config::schema::<soccer::Config>() {
        // Not the defaults and the limits: the host reads the file, and gives the values.
        cfg.write(format!("{}: {:?}\n", entry.path, entry.kind).as_bytes());
    }

    [shared.finish(), given.finish(), state_hash::<soccer::Output>(), cfg.finish()]
}

/// What the host knows about the code it runs.
#[repr(C)]
pub struct Table {
    /// First, so that a host can read and compare it in whatever table a library gives it.
    pub interface: [u64; PARTS.len()],
    /// Of the state. The code can go on with the state of other code that has the same.
    state_hash: u64,
    state_size: usize,
    state_align: usize,
    /// Makes a new state in memory of that size and alignment, unless it fails.
    start: unsafe fn(state: *mut u8, seed: u64) -> Option<Failure>,
    /// What a state looks like in a recording.
    state_desc: &'static TypeDesc,
    /// Encodes a state that `start` or `restore` has made into `state_desc.size` bytes.
    save: unsafe fn(state: *const u8, out: &mut [u8]),
    /// Makes a state of such bytes in memory of that size and alignment, unless they are none.
    restore: unsafe fn(state: *mut u8, bytes: &[u8]) -> bool,
    /// Runs on a state that `start` or `restore` has made.
    tick: unsafe fn(state: *mut u8, call: &mut Call<'_>),
}

/// The arguments and the results of a tick.
#[repr(C)]
struct Call<'a> {
    tick: TickInfo,
    world: &'a WorldFrame,
    world_arrival: Option<Timestamp>,
    team: TeamColor,
    feedback: &'a Feedback,
    manual: &'a Manual,
    play: bool,
    cfg: &'a soccer::Config,
    jobs: &'a mut Jobs,
    debug: &'a mut Buffer,
    ctx: Context,
    out: &'a mut soccer::Output,
    failure: Option<Failure>,
}

/// A panic on its way to the host. Neither its payload nor a `String` can go there, because the host
/// has another allocator and another std.
#[repr(C)]
struct Failure {
    message: FixedStr<400>,
    location: FixedStr<200>,
}

/// Lets no panic out.
fn caught(code: impl FnOnce()) -> Option<Failure> {
    let panic = guard::run(code).err()?;
    Some(Failure { message: panic.message.as_str().into(), location: panic.location.as_str().into() })
}

/// The other end of [`caught`]: the panic goes on in the host.
fn go_on(failure: Option<Failure>) {
    if let Some(Failure { message, location }) = failure {
        guard::resume(Panic { message: message.to_string(), location: location.to_string() });
    }
}

impl Table {
    pub fn new<C: Code>() -> Self {
        const { assert!(align_of::<C::State>() <= ALIGN, "no state needs more than a cache line") };
        Self {
            interface: interface(),
            state_hash: state_hash::<C::State>(),
            state_size: size_of::<C::State>(),
            state_align: align_of::<C::State>(),
            start: start::<C>,
            state_desc: C::State::DESC,
            save: save::<C>,
            restore: restore::<C>,
            tick: tick::<C>,
        }
    }

    /// The table of a library if the host can use it, or which of the [`PARTS`] differs.
    ///
    /// # Safety
    /// `table` must be what the function of an [`export!`] returned, in a library that stays
    /// loaded.
    pub unsafe fn check(table: *const Self) -> Result<&'static Self, &'static str> {
        let ours = linked().interface;
        for (i, part) in PARTS.into_iter().enumerate() {
            // SAFETY: every table begins with the first hash, and it tells whether the rest is
            // what this build thinks it is, so nothing is read past it if it differs.
            let theirs = unsafe { table.cast::<u64>().add(i).read() };
            if theirs != ours[i] {
                return Err(part);
            }
        }
        // SAFETY: the other side was built from the same declaration by the same compiler, and the
        // table is a static of a library that stays.
        Ok(unsafe { &*table })
    }

    /// Whether this code can go on with a state of the `other`.
    pub fn has_state_of(&self, other: &Self) -> bool {
        // The size and the alignment are part of the hash.
        self.state_hash == other.state_hash
    }
}

/// The code that this program or library was built with.
pub fn linked() -> &'static Table {
    static TABLE: OnceLock<Table> = OnceLock::new();
    TABLE.get_or_init(Table::new::<Soccer>)
}

/// # Safety
/// `state` must be valid for writes of a `C::State`, and aligned for it.
unsafe fn start<C: Code>(state: *mut u8, seed: u64) -> Option<Failure> {
    caught(|| {
        let new = C::start(seed);
        // SAFETY: by contract.
        unsafe { state.cast::<C::State>().write(new) };
    })
}

/// # Safety
/// `state` must point to a `C::State` that nothing changes meanwhile.
unsafe fn save<C: Code>(state: *const u8, out: &mut [u8]) {
    // SAFETY: by contract.
    let state = unsafe { &*state.cast::<C::State>() };
    // Derived code cannot fail, since `out` has the right size. A panic of any other must not get out,
    // and leaves a damaged state in the recording.
    let _ = caught(|| state.write(out));
}

/// # Safety
/// `state` must be valid for writes of a `C::State`, and aligned for it.
unsafe fn restore<C: Code>(state: *mut u8, bytes: &[u8]) -> bool {
    let Ok(Some(read)) = guard::run(|| C::State::read(bytes)) else { return false };
    // SAFETY: by contract.
    unsafe { state.cast::<C::State>().write(read) };
    true
}

/// # Safety
/// `state` must point to a `C::State` that nothing else uses.
unsafe fn tick<C: Code>(state: *mut u8, call: &mut Call<'_>) {
    // SAFETY: by contract.
    let state = unsafe { &mut *state.cast::<C::State>() };
    let input = soccer::Input {
        tick: call.tick,
        world: call.world,
        world_arrival: call.world_arrival,
        team: call.team,
        feedback: call.feedback,
        manual: call.manual,
        play: call.play,
    };
    call.failure = caught(|| {
        let _sink = install(call.debug, call.ctx);
        C::tick(state, &input, call.cfg, call.jobs, call.out);
    });
}

/// Exports the function that a host looks for in a library.
#[macro_export]
macro_rules! export {
    ($code:ty) => {
        /// The host calls it once, before anything else in here. Null if that panics.
        #[unsafe(no_mangle)]
        pub extern "C" fn tyr_ai() -> *const $crate::Table {
            static TABLE: ::std::sync::OnceLock<$crate::Table> = ::std::sync::OnceLock::new();
            $crate::first_call(|| TABLE.get_or_init($crate::Table::new::<$code>))
        }
    };
}

/// The name of the function of [`export!`].
pub const SYMBOL: &[u8] = b"tyr_ai";
/// Its type.
pub type Symbol = extern "C" fn() -> *const Table;

#[doc(hidden)]
pub fn first_call(table: impl FnOnce() -> &'static Table) -> *const Table {
    guard::remember_every_panic();
    guard::run(table).map_or(std::ptr::null(), std::ptr::from_ref)
}

/// The most that a state may be aligned to.
const ALIGN: usize = 64;

#[derive(Clone, Copy)]
#[repr(C, align(64))]
struct Chunk([MaybeUninit<u8>; ALIGN]);

/// The AI of one team: the code that it runs now, and its state.
pub struct Ai {
    code: &'static Table,
    state: Box<[Chunk]>,
    /// `state` is one that `code` or code with the same `state_hash` has made.
    started: bool,
}

impl Ai {
    /// [`start`](Self::start) it before its first tick.
    pub fn new(code: &'static Table) -> Self {
        let empty = Chunk([MaybeUninit::uninit(); ALIGN]);
        Self { code, state: vec![empty; code.state_size.div_ceil(ALIGN)].into(), started: false }
    }

    /// Forgets everything, whatever a panic left of it, and draws its random numbers from `seed`. A
    /// panic in the code comes out as in [`tick`](Self::tick).
    pub fn start(&mut self, seed: u64) {
        self.started = false;
        // SAFETY: `new` made the memory large enough for this code. It is aligned to `ALIGN`, and
        // `Table::new` compiles only for a state that needs no more.
        go_on(unsafe { (self.code.start)(self.state.as_mut_ptr().cast(), seed) });
        self.started = true;
    }

    /// What the state looks like in a recording.
    pub fn desc(&self) -> &'static TypeDesc {
        self.code.state_desc
    }

    /// Encodes the state into exactly as many bytes as [`desc`](Self::desc) says.
    pub fn save(&self, out: &mut [u8]) {
        assert!(self.started, "an AI has to be started before it has a state");
        assert_eq!(out.len(), self.code.state_desc.size);
        // SAFETY: it is started, so there is a state, and `&self` means that nothing changes it.
        unsafe { (self.code.save)(self.state.as_ptr().cast(), out) };
    }

    /// Goes on with a state from a recording, which another build may have made. False when that is no
    /// state of this code; then it has to be [started](Self::start).
    pub fn restore(&mut self, message: &Message<'_>) -> bool {
        let desc = self.code.state_desc;
        self.started = message.ty.layout_hash == layout_hash(desc)
            && message.bytes.len() == desc.size
            // SAFETY: as in `start`.
            && unsafe { (self.code.restore)(self.state.as_mut_ptr().cast(), message.bytes) };
        self.started
    }

    pub fn code(&self) -> &'static Table {
        self.code
    }

    /// Goes on with other code. Returns whether it kept its state, which it does if that has the
    /// same type; otherwise it is as [`new`](Self::new), which allocates. So does the first tick on
    /// each thread, for the library's own thread-locals.
    pub fn play_with(&mut self, code: &'static Table) -> bool {
        let same = code.has_state_of(self.code);
        if same {
            self.code = code;
        } else {
            *self = Self::new(code);
        }
        same
    }

    /// One tick, whose debug items go to `debug`. A panic in the code comes out of here as one of
    /// the host, for the [`guard::run`] around it.
    pub fn tick(
        &mut self,
        input: &soccer::Input<'_>,
        cfg: &soccer::Config,
        jobs: &mut Jobs,
        debug: &mut Buffer,
        ctx: Context,
        out: &mut soccer::Output,
    ) {
        assert!(self.started, "an AI has to be started before it ticks");
        let mut call = Call {
            tick: input.tick,
            world: input.world,
            world_arrival: input.world_arrival,
            team: input.team,
            feedback: input.feedback,
            manual: input.manual,
            play: input.play,
            cfg,
            jobs,
            debug,
            ctx,
            out,
            failure: None,
        };
        // SAFETY: it is started, so the state is one of this code or of code with the same type of
        // state, and `&mut self` means that nothing else uses it.
        unsafe { (self.code.tick)(self.state.as_mut_ptr().cast(), &mut call) };
        go_on(call.failure);
    }
}
