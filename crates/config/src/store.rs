//! The layers of one config: defaults, project file, per-machine file, live edits.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use toml_edit::{Document, DocumentMut, Item, Value};

use crate::edit::put;
use crate::value::{Loader, Problem, ProblemKind, Source};
use crate::{Config, Entry, Restart, schema};

/// A change of one effective value, or an edit that is not saved yet. Values are TOML text.
#[derive(Clone, PartialEq, Debug)]
pub struct Change {
    pub path: String,
    pub old: String,
    pub new: String,
    /// The layer the new value comes from.
    pub source: Source,
    /// What has to restart before the change takes effect. The new value is in
    /// [`Store::value`] either way.
    pub restart: Restart,
}

/// Which file a save goes to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SaveTo {
    /// The per-machine file for a value marked `user`, and for one that the file already
    /// overrides, since a value saved below an override would not take effect. The project
    /// file for the rest.
    Home,
    /// The per-machine file.
    User,
}

/// One config with its files. It belongs to one thread; see [`Shared`](crate::Shared) for
/// handing the value to others.
///
/// Nothing is written except by [`save`](Self::save).
pub struct Store<T> {
    schema: Vec<Entry>,
    project: Layer,
    user: Layer,
    /// Edits that are applied and not saved: an index into `schema` and the value.
    edits: Vec<(usize, Value)>,
    value: T,
    /// The effective values as TOML text, one per schema entry.
    texts: Vec<String>,
    /// The same without the edits.
    saved_texts: Vec<String>,
    default_problems: Vec<Problem>,
    problems: Vec<Problem>,
}

impl<T: Config + Default> Store<T> {
    /// Reads both files. A file that is missing or broken contributes nothing and is listed
    /// in [`problems`](Self::problems), except that the per-machine file may be missing.
    pub fn open(project: impl Into<PathBuf>, user: impl Into<PathBuf>) -> Self {
        let mut default_problems = vec![];
        let defaults = Item::Value(T::default().to_toml());
        T::default().load(&defaults, &mut Loader::new(Source::Default, "", &mut default_problems));

        let mut store = Self {
            schema: schema::<T>(),
            project: Layer::new(Source::Project, project.into()),
            user: Layer::new(Source::User, user.into()),
            edits: vec![],
            value: T::default(),
            texts: vec![],
            saved_texts: vec![],
            default_problems,
            problems: vec![],
        };
        store.project.read();
        store.user.read();
        store.texts = store.texts_of(&T::default());
        store.rebuild();
        store
    }

    /// The effective value.
    pub fn value(&self) -> &T {
        &self.value
    }

    /// Every value of the tree, in declaration order.
    pub fn schema(&self) -> &[Entry] {
        &self.schema
    }

    /// The effective values as TOML text, in the order of [`schema`](Self::schema).
    pub fn texts(&self) -> &[String] {
        &self.texts
    }

    /// Everything that is wrong with the files now, and any default that its own `range`
    /// rejects.
    pub fn problems(&self) -> &[Problem] {
        &self.problems
    }

    /// Changes one value until the next restart, or for good after a [`save`](Self::save).
    /// `toml_text` is the TOML form of the value, such as `600.0` or `"300ms"` with its quotes.
    pub fn set(&mut self, path: &str, toml_text: &str) -> Result<Vec<Change>, Problem> {
        let problem = |kind, message: String| {
            let path = path.to_string();
            Problem { source: Source::Edit, kind, path, line: 0, column: 0, message }
        };
        let Some(index) = self.schema.iter().position(|entry| entry.path == path) else {
            return Err(problem(ProblemKind::UnknownKey, "there is no such config value".into()));
        };
        let value: Value = toml_text.trim().parse().map_err(|error: toml_edit::TomlError| {
            problem(ProblemKind::Syntax, error.message().to_string())
        })?;
        let mut doc = DocumentMut::new();
        put(&mut doc, path, value).map_err(|message| problem(ProblemKind::WrongType, message))?;
        let mut edited = self.value.clone();
        let mut problems = vec![];
        edited.load(doc.as_item(), &mut Loader::new(Source::Edit, "", &mut problems));
        if let Some(problem) = problems.into_iter().next() {
            return Err(problem);
        }

        // Kept in the form the type writes, so `600` for a float becomes `600.0`.
        let tree = Item::Value(edited.to_toml());
        let value = find(&tree, path).and_then(Item::as_value).expect("the schema and to_toml agree").clone();
        self.edits.retain(|(edit, _)| *edit != index);
        self.edits.push((index, value));
        Ok(self.rebuild())
    }

    /// The edits that are not saved, oldest first. `old` is the value without the edit.
    pub fn pending(&self) -> Vec<Change> {
        let changes = self.edits.iter().map(|(index, value)| Change {
            path: self.schema[*index].path.clone(),
            old: self.saved_texts[*index].clone(),
            new: value.to_string(),
            source: Source::Edit,
            restart: self.schema[*index].restart,
        });
        changes.collect()
    }

    /// Drops the pending edits at or below `path`; an empty path means all of them.
    pub fn revert(&mut self, path: &str) -> Vec<Change> {
        let schema = &self.schema;
        self.edits.retain(|(index, _)| !is_at_or_below(&schema[*index].path, path));
        self.rebuild()
    }

    /// Writes the pending edits at or below `path` (all of them for an empty path) to their
    /// files, keeping whatever else the files hold.
    ///
    /// Each file is read again first, so a change made outside since the last poll is kept
    /// and shows up in the returned changes. A file that is not valid TOML is not written.
    /// Edits that could not be saved stay pending, and the second list says why.
    pub fn save(&mut self, path: &str, to: SaveTo) -> (Vec<Change>, Vec<Problem>) {
        let (mut project, mut user) = (vec![], vec![]);
        for (index, value) in &self.edits {
            let entry = &self.schema[*index];
            if !is_at_or_below(&entry.path, path) {
                continue;
            }
            let to_user = to == SaveTo::User || entry.user || self.user.find(&entry.path).is_some();
            let file = if to_user { &mut user } else { &mut project };
            file.push((entry.path.as_str(), value));
        }
        let mut failed = vec![];
        failed.extend(self.project.write(&project).err());
        failed.extend(self.user.write(&user).err());
        // An edit that is now in a file equals the value below it, so this drops it.
        (self.rebuild(), failed)
    }

    /// Looks for outside changes to the files, and reads a file again once its time and
    /// length have been the same for two calls in a row: an editor may truncate a file and
    /// then write it, and an empty file would reset every value for a moment.
    ///
    /// Returns `None` when nothing was read. An empty list means that something was, and only
    /// [`problems`](Self::problems) may have changed.
    pub fn poll(&mut self) -> Option<Vec<Change>> {
        let project = self.project.poll();
        let user = self.user.poll();
        (project || user).then(|| self.rebuild())
    }

    /// The effective value as a TOML document that [`from_text`] reads back.
    pub fn text(&self) -> String {
        to_text(&self.value)
    }

    /// Where the effective value at `index` in the schema comes from.
    pub fn source(&self, index: usize) -> Source {
        if self.edits.iter().any(|(edit, _)| *edit == index) {
            return Source::Edit;
        }
        let path = &self.schema[index].path;
        let rejected = |source| {
            self.problems.iter().any(|problem| {
                problem.source == source
                    && matches!(problem.kind, ProblemKind::WrongType | ProblemKind::OutOfRange)
                    && is_at_or_below(&problem.path, path)
            })
        };
        [&self.user, &self.project]
            .into_iter()
            .find(|layer| layer.find(path).is_some() && !rejected(layer.source))
            .map_or(Source::Default, |layer| layer.source)
    }

    /// Computes the effective value from the layers and returns what changed.
    fn rebuild(&mut self) -> Vec<Change> {
        self.problems.clone_from(&self.default_problems);
        let mut value = T::default();
        for layer in [&self.project, &self.user] {
            self.problems.extend(layer.problem.clone());
            let mut loader = Loader::new(layer.source, layer.doc.raw(), &mut self.problems);
            value.load(layer.doc.as_item(), &mut loader);
        }
        self.saved_texts = self.texts_of(&value);

        let saved_texts = &self.saved_texts;
        self.edits.retain(|(index, value)| value.to_string() != saved_texts[*index]);
        let mut edits = DocumentMut::new();
        for (index, value) in &self.edits {
            put(&mut edits, &self.schema[*index].path, value.clone()).expect("the schema is a tree");
        }
        value.load(edits.as_item(), &mut Loader::new(Source::Edit, "", &mut self.problems));

        self.value = value;
        let old = std::mem::take(&mut self.texts);
        self.texts = self.texts_of(&self.value);
        let changed = (0..self.schema.len()).filter(|&i| old[i] != self.texts[i]);
        let changes = changed.map(|i| Change {
            path: self.schema[i].path.clone(),
            old: old[i].clone(),
            new: self.texts[i].clone(),
            source: self.source(i),
            restart: self.schema[i].restart,
        });
        changes.collect()
    }

    fn texts_of(&self, value: &T) -> Vec<String> {
        let tree = Item::Value(value.to_toml());
        let text = |entry: &Entry| find(&tree, &entry.path).map(Item::to_string).unwrap_or_default();
        self.schema.iter().map(text).collect()
    }
}

/// Reads a config from text, for example the one stored in a recording. The problems name
/// the project file as their source.
pub fn from_text<T: Config + Default>(text: &str) -> (T, Vec<Problem>) {
    let mut value = T::default();
    let mut problems = vec![];
    match parse(Source::Project, text) {
        Ok(doc) => value.load(doc.as_item(), &mut Loader::new(Source::Project, text, &mut problems)),
        Err(problem) => problems.push(problem),
    }
    (value, problems)
}

/// Every value of `value` as a TOML document.
pub fn to_text<T: Config + Default>(value: &T) -> String {
    let tree = Item::Value(value.to_toml());
    let mut doc = DocumentMut::new();
    for entry in schema::<T>() {
        let value = find(&tree, &entry.path).and_then(Item::as_value).expect("the schema and to_toml agree");
        put(&mut doc, &entry.path, value.clone()).expect("the schema is a tree");
    }
    doc.to_string()
}

fn find<'a>(root: &'a Item, path: &str) -> Option<&'a Item> {
    path.split('.').try_fold(root, |item, key| item.get(key))
}

/// Whether `path` is `parent` or lies inside it.
fn is_at_or_below(path: &str, parent: &str) -> bool {
    parent.is_empty()
        || path.strip_prefix(parent).is_some_and(|rest| rest.is_empty() || rest.starts_with(['.', '[']))
}

fn parse(source: Source, text: &str) -> Result<Document<String>, Problem> {
    Document::parse(text.to_string()).map_err(|error| {
        let mut problems = vec![];
        let offset = error.span().map(|span| span.start);
        Loader::new(source, text, &mut problems).problem_at(
            offset,
            ProblemKind::Syntax,
            error.message().trim().replace('\n', ", "),
        );
        problems.remove(0)
    })
}

/// Modification time and length. `None` when there is no file.
type Stamp = Option<(SystemTime, u64)>;

fn stamp(path: &Path) -> Stamp {
    let meta = fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// One file and the last good content read from it.
struct Layer {
    source: Source,
    path: PathBuf,
    /// Survives a later failure to read or parse the file.
    doc: Document<String>,
    /// What is wrong with the file as a whole.
    problem: Option<Problem>,
    /// The state of the file that `doc` or `problem` describes.
    loaded: Stamp,
    /// The state of the file at the last poll.
    seen: Stamp,
}

impl Layer {
    fn new(source: Source, path: PathBuf) -> Self {
        let doc = Document::parse(String::new()).expect("empty text is valid TOML");
        Self { source, path, doc, problem: None, loaded: None, seen: None }
    }

    fn find(&self, path: &str) -> Option<&Item> {
        find(self.doc.as_item(), path)
    }

    fn file_problem(&self, message: String) -> Problem {
        let message = format!("{}: {message}", self.path.display());
        Problem {
            source: self.source,
            kind: ProblemKind::File,
            path: String::new(),
            line: 0,
            column: 0,
            message,
        }
    }

    fn poll(&mut self) -> bool {
        let now = stamp(&self.path);
        let settled = now == self.seen;
        self.seen = now;
        settled && now != self.loaded && self.read()
    }

    /// Reads the file. Returns whether there is anything new to report.
    fn read(&mut self) -> bool {
        // Taken before reading, so that a write in between is seen by the next poll.
        let now = stamp(&self.path);
        let problem = match fs::read_to_string(&self.path) {
            Ok(text) => {
                self.loaded = now;
                match parse(self.source, &text) {
                    Ok(doc) => {
                        self.doc = doc;
                        self.problem = None;
                        return true;
                    }
                    Err(problem) => Some(problem),
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                self.loaded = None;
                let optional = self.source == Source::User && self.doc.raw().is_empty();
                (!optional).then(|| self.file_problem("the file does not exist".into()))
            }
            // `loaded` stays, so the next poll tries again: on Windows an editor can hold the
            // file for a moment.
            Err(error) => Some(self.file_problem(error.to_string())),
        };
        let news = problem != self.problem;
        self.problem = problem;
        news
    }

    /// Sets these values in the file. On failure the file is as it was.
    fn write(&mut self, edits: &[(&str, &Value)]) -> Result<(), Problem> {
        if edits.is_empty() {
            return Ok(());
        }
        let text = match fs::read_to_string(&self.path) {
            Ok(text) => text,
            // The last good content, whose values are still in force, or nothing.
            Err(error) if error.kind() == io::ErrorKind::NotFound => self.doc.raw().to_string(),
            Err(error) => return Err(self.file_problem(error.to_string())),
        };
        let mut doc = parse(self.source, &text)?.into_mut();
        for (path, value) in edits {
            put(&mut doc, path, (*value).clone()).map_err(|message| self.file_problem(message))?;
        }
        let mut new_text = doc.to_string();
        // toml_edit writes `\n`, also into a file that Git checked out with `\r\n`.
        if text.contains("\r\n") {
            new_text = new_text.replace("\r\n", "\n").replace('\n', "\r\n");
        }
        let new_doc = parse(self.source, &new_text)?;
        let written = write_whole(&self.path, &new_text).map_err(|e| self.file_problem(e.to_string()))?;
        self.doc = new_doc;
        self.problem = None;
        self.loaded = written;
        self.seen = written;
        Ok(())
    }
}

/// Writes a file beside `path` and renames it over, so that a crash leaves the old content or
/// the new and never a part. Returns the stamp of what was written.
fn write_whole(path: &Path, text: &str) -> io::Result<Stamp> {
    // Follow a symlink instead of replacing it.
    let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut temporary = path.clone().into_os_string();
    temporary.push(".tmp");
    let temporary = PathBuf::from(temporary);
    let written = fs::write(&temporary, text).and_then(|()| {
        // Taken before the rename: a write by someone else after it must look like a change.
        let written = stamp(&temporary);
        fs::rename(&temporary, &path).map(|()| written)
    });
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    written
}
