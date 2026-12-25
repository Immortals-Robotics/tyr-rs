//! Finding out that the AI was built again, and loading it.
//!
//! ```sh
//! cargo run -p tyr --features hot-reload      # plays with the AI it was built with
//! cargo build -p soccer-hot                   # and now with the one that this has built
//! ```
//!
//! What a library has to look like, and what happens to the state of the AI, is described in the
//! crate `hot`.

#![allow(unsafe_code)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};
use std::time::SystemTime;
use std::{env, fmt, fs, io, process, ptr};

use hot::Table;
use libloading::Library;

/// The code of an AI, linked in or loaded. Two are equal only if they are the same copy.
#[derive(Clone, Copy)]
pub struct Code(&'static Table);

impl Code {
    pub fn table(self) -> &'static Table {
        self.0
    }
}

impl PartialEq for Code {
    fn eq(&self, other: &Self) -> bool {
        ptr::eq(self.0, other.0)
    }
}
impl Eq for Code {}

impl fmt::Debug for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Code({:p})", self.0)
    }
}

/// The code that was loaded last, for the threads that run it.
#[derive(Default)]
pub struct Newest(AtomicPtr<Table>);

impl Newest {
    pub fn publish(&self, code: Code) {
        self.0.store(ptr::from_ref(code.0).cast_mut(), Ordering::Release);
    }

    /// `None` until something was loaded.
    pub fn newest(&self) -> Option<Code> {
        // SAFETY: null, or from the `&'static` of a `Code`.
        unsafe { self.0.load(Ordering::Acquire).as_ref() }.map(Code)
    }
}

#[derive(Debug)]
pub enum Error {
    /// The library cannot be copied or loaded, or is not one of ours.
    Load(String),
    /// It was built for another stack: this part of the interface differs.
    Interface(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Load(why) => write!(f, "the new one cannot be loaded: {why}"),
            Self::Interface(part) => write!(f, "{part} changed, and that needs a restart of the stack"),
        }
    }
}

impl std::error::Error for Error {}

/// Where `cargo build -p soccer-hot` puts the library: beside this program, if the profile is the
/// same.
pub fn library() -> io::Result<PathBuf> {
    let name = format!("{}soccer_hot{}", env::consts::DLL_PREFIX, env::consts::DLL_SUFFIX);
    Ok(env::current_exe()?.with_file_name(name))
}

/// What the names of the copies begin with.
const COPY: &str = "tyr-loaded-";

/// Loads a library, for good.
///
/// It loads a copy, because Windows does not let anybody write to a loaded library, and because the
/// others do not load a second one from the same place.
pub fn load(library: &Path) -> Result<Code, Error> {
    static COPIES: AtomicU32 = AtomicU32::new(0);
    let number = COPIES.fetch_add(1, Ordering::Relaxed);
    let copy = format!("{COPY}{}-{number}{}", process::id(), env::consts::DLL_SUFFIX);
    let copy = library.with_file_name(copy);
    fs::copy(library, &copy).map_err(|error| Error::Load(error.to_string()))?;
    let code = load_copy(&copy);
    // Windows keeps the file for as long as it is loaded; see `Watcher::new`.
    let _ = fs::remove_file(&copy);
    code
}

fn load_copy(copy: &Path) -> Result<Code, Error> {
    let fail = |error: libloading::Error| Error::Load(error.to_string());
    // SAFETY: a library of ours runs nothing when it is loaded. That another one lies in its place is
    // up to whoever builds here.
    let library = unsafe { open(copy) }.map_err(fail)?;
    // SAFETY: only `hot::export!` makes a function of this name, and it makes it of this type.
    let table = unsafe { library.get::<hot::Symbol>(hot::SYMBOL) }.map(|function| function()).map_err(fail);
    // Also after an error: the function may have run, and has installed a panic hook in there.
    std::mem::forget(library);
    let table = table?;
    if table.is_null() {
        return Err(Error::Load("it panics before it can play".into()));
    }
    // SAFETY: that function has returned it, and the library stays loaded.
    unsafe { Table::check(table) }.map(Code).map_err(Error::Interface)
}

/// Resolves every symbol now, because later would be in the middle of a tick.
///
/// # Safety
/// What the library does when it is loaded must be sound.
#[cfg(unix)]
unsafe fn open(path: &Path) -> Result<Library, libloading::Error> {
    use libloading::os::unix;
    // SAFETY: by contract.
    unsafe { unix::Library::open(Some(path), unix::RTLD_NOW | unix::RTLD_LOCAL) }.map(Library::from)
}

/// Windows always resolves every symbol.
///
/// # Safety
/// What the library does when it is loaded must be sound.
#[cfg(windows)]
unsafe fn open(path: &Path) -> Result<Library, libloading::Error> {
    // SAFETY: by contract.
    unsafe { Library::new(path) }
}

/// When a file was written and how long it is.
type Stamp = (SystemTime, u64);

/// Loads a library when it changes. What lies there at the start does not count: `cargo run` has just
/// built the program with an AI that is at least as new.
///
/// Whoever writes the library should put it there in one go, as cargo does. Nothing can tell that a
/// file which stopped growing for a moment is not complete, and the system may load it all the same.
pub struct Watcher {
    library: PathBuf,
    /// Loaded or given up.
    known: Option<Stamp>,
    /// As it was at the last [`poll`](Self::poll). The linker may still be writing it.
    last: Option<Stamp>,
    failures: u32,
}

impl Watcher {
    pub fn new(library: &Path) -> Self {
        // What earlier programs could not delete. Windows refuses for those that still run.
        for file in library.parent().and_then(|dir| fs::read_dir(dir).ok()).into_iter().flatten().flatten() {
            if file.file_name().as_encoded_bytes().starts_with(COPY.as_bytes()) {
                let _ = fs::remove_file(file.path());
            }
        }
        let known = stamp(library);
        Self { library: library.into(), known, last: known, failures: 0 }
    }

    pub fn library(&self) -> &Path {
        &self.library
    }

    /// To be called a few times a second. A library is loaded when it is new and has not changed
    /// since the last call.
    pub fn poll(&mut self) -> Option<Result<Code, Error>> {
        /// Something else may have its hands on a new file for a moment, such as a virus scanner.
        const TRIES: u32 = 5;
        let now = stamp(&self.library);
        if now != self.last {
            self.last = now;
            self.failures = 0;
            return None;
        }
        if now.is_none() || now == self.known {
            return None;
        }
        let result = load(&self.library);
        if let Err(Error::Load(_)) = result {
            self.failures += 1;
            if self.failures < TRIES {
                return None;
            }
        }
        self.known = now;
        Some(result)
    }
}

fn stamp(path: &Path) -> Option<Stamp> {
    let file = fs::metadata(path).ok()?;
    Some((file.modified().ok()?, file.len()))
}
