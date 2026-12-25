//! The layers of one config: defaults, project file, per-machine file, live edits.

use std::fs::{self, File};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use toml_edit::{Document, DocumentMut, Item, Value};

use crate::edit::{put, rebase, remove};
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
    /// [`Store::value`] either way, and in [`Store::running`] only when nothing has to.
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

enum Edit {
    Set(Value),
    /// Take the value from this layer or the ones below it.
    Reset(Source),
}

/// One config with its files. It belongs to one thread; see [`Shared`](crate::Shared) for
/// handing the value to others.
///
/// Nothing is written except by [`save`](Self::save).
pub struct Store<T> {
    schema: Vec<Entry>,
    project: Layer,
    user: Layer,
    /// Edits that are applied and not saved, by index into `schema`.
    edits: Vec<(usize, Edit)>,
    value: T,
    /// The value when the store was opened.
    startup: T,
    /// The effective values as TOML text, one per schema entry.
    texts: Vec<String>,
    /// The value without the edits.
    saved: Item,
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
            startup: T::default(),
            texts: vec![],
            saved: defaults,
            default_problems,
            problems: vec![],
        };
        for layer in [&mut store.project, &mut store.user] {
            let contents = layer.contents();
            layer.take(contents);
        }
        store.rebuild();
        store.startup = store.value.clone();
        store
    }

    /// The effective value, for the editor. Modules get [`running`](Self::running).
    pub fn value(&self) -> &T {
        &self.value
    }

    /// The value to hand to the modules: the effective one, except that a value tagged
    /// `restart` stays what it was when the store was opened.
    pub fn running(&self) -> T {
        let mut value = self.value.clone();
        value.hold_restart(&self.startup);
        value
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
        put(&mut doc, path, value, None).map_err(|message| problem(ProblemKind::WrongType, message))?;
        let mut edited = self.value.clone();
        let mut problems = vec![];
        edited.load(doc.as_item(), &mut Loader::new(Source::Edit, "", &mut problems));
        if let Some(problem) = problems.into_iter().next() {
            return Err(problem);
        }

        // Kept in the form the type writes, so `600` for a float becomes `600.0`.
        let tree = Item::Value(edited.to_toml());
        let value = as_value(&tree, path).expect("the schema and to_toml agree").clone();
        self.edits.retain(|(edit, _)| *edit != index);
        self.edits.push((index, Edit::Set(value)));
        Ok(self.rebuild())
    }

    /// Takes the values at or below `path` back to `layer`: [`Source::Project`] drops what the
    /// per-machine file overrides, [`Source::Default`] what either file says. Like
    /// [`set`](Self::set) it is live at once, and a save removes the keys from the files.
    pub fn reset(&mut self, path: &str, layer: Source) -> Vec<Change> {
        let schema = &self.schema;
        self.edits.retain(|(index, _)| !is_at_or_below(&schema[*index].path, path));
        let below = (0..schema.len()).filter(|&i| is_at_or_below(&schema[i].path, path));
        self.edits.extend(below.map(|index| (index, Edit::Reset(layer))));
        self.rebuild()
    }

    /// The edits that are not saved, oldest first. `old` is the value without the edit; it can
    /// equal `new` after a [`reset`](Self::reset), which still has a key to remove.
    pub fn pending(&self) -> Vec<Change> {
        let changes = self.edits.iter().map(|&(index, _)| Change {
            path: self.schema[index].path.clone(),
            old: find(&self.saved, &self.schema[index].path).map(Item::to_string).unwrap_or_default(),
            new: self.texts[index].clone(),
            source: self.source(index),
            restart: self.schema[index].restart,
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
    /// files, keeping whatever else the files hold. A [`reset`](Self::reset) goes to every file
    /// that has the key, whatever `to` says.
    ///
    /// Each file is read again first, so a change made outside since the last poll is kept
    /// and shows up in the returned changes. Nothing is written to a file that is not valid
    /// TOML, that is read-only, or that another program is changing at the moment; nor is an
    /// edit that would not read back from the file. Edits that could not be saved stay pending,
    /// and the second list says why.
    pub fn save(&mut self, path: &str, to: SaveTo) -> (Vec<Change>, Vec<Problem>) {
        if !self.edits.iter().any(|(index, _)| is_at_or_below(&self.schema[*index].path, path)) {
            return (vec![], vec![]);
        }
        let old = self.texts.clone();
        let mut failed = vec![];
        // First, because what it overrides decides where an edit goes.
        let user = self.user.sync();
        let project = self.project.sync();
        self.rebuild();

        let (mut for_project, mut for_user) = (vec![], vec![]);
        for (index, edit) in &self.edits {
            let entry = &self.schema[*index];
            if !is_at_or_below(&entry.path, path) {
                continue;
            }
            let overridden = self.user.find(&entry.path).is_some();
            match edit {
                Edit::Set(value) => {
                    let to_user = to == SaveTo::User || entry.user || overridden;
                    let write = Write {
                        path: &entry.path,
                        value: Some(value),
                        base: as_value(&self.saved, &entry.path),
                    };
                    if to_user { &mut for_user } else { &mut for_project }.push(write);
                }
                Edit::Reset(layer) => {
                    let write = || Write { path: &entry.path, value: None, base: None };
                    if overridden {
                        for_user.push(write());
                    }
                    if *layer < Source::Project && self.project.find(&entry.path).is_some() {
                        for_project.push(write());
                    }
                }
            }
        }
        match user {
            Err(problem) => failed.push(problem),
            Ok(()) => {
                if !for_project.is_empty() {
                    match project {
                        Err(problem) => failed.push(problem),
                        Ok(()) => self.project.write::<T>(&for_project, &mut failed),
                    }
                }
                self.user.write::<T>(&for_user, &mut failed);
            }
        }
        // An edit that is now in a file equals the value below it, so this drops it.
        self.rebuild();
        (self.changes_since(&old), failed)
    }

    /// Looks for outside changes to the files, and takes over new content once it has been the
    /// same for two calls in a row: an editor may truncate a file and then write it, and an
    /// empty file would reset every value for a moment.
    ///
    /// Returns `None` when nothing was taken over. An empty list means that something was, and
    /// only [`problems`](Self::problems) may have changed.
    pub fn poll(&mut self) -> Option<Vec<Change>> {
        let project = self.project.poll();
        let user = self.user.poll();
        (project || user).then(|| self.rebuild())
    }

    /// The effective value as a TOML document that [`from_text`] reads back. For what the
    /// modules run with, as a recording needs it, use [`to_text`] on [`running`](Self::running).
    pub fn text(&self) -> String {
        to_text(&self.value)
    }

    /// Where the effective value at `index` in the schema comes from.
    pub fn source(&self, index: usize) -> Source {
        let top = match self.edits.iter().find(|(edit, _)| *edit == index) {
            Some((_, Edit::Set(_))) => return Source::Edit,
            Some((_, Edit::Reset(layer))) => *layer,
            None => Source::User,
        };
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
            .find(|layer| layer.source <= top && layer.find(path).is_some() && !rejected(layer.source))
            .map_or(Source::Default, |layer| layer.source)
    }

    /// Computes the effective value from the layers and returns what changed.
    fn rebuild(&mut self) -> Vec<Change> {
        self.problems.clone_from(&self.default_problems);
        let mut saved = T::default();
        // What the files will say once the resets are saved.
        let mut value = T::default();
        for layer in [&self.project, &self.user] {
            self.problems.extend(layer.problem.clone());
            saved.load(
                layer.doc.as_item(),
                &mut Loader::new(layer.source, layer.doc.raw(), &mut self.problems),
            );
            let mut doc = layer.doc.clone().into_mut();
            for (index, edit) in &self.edits {
                if matches!(edit, Edit::Reset(to) if *to < layer.source) {
                    remove(&mut doc, &self.schema[*index].path);
                }
            }
            value.load(doc.as_item(), &mut Loader::new(layer.source, "", &mut vec![]));
        }
        let base = std::mem::replace(&mut self.saved, Item::Value(saved.to_toml()));

        let mut edits = DocumentMut::new();
        self.edits.retain_mut(|(index, edit)| {
            let path = &self.schema[*index].path;
            match edit {
                Edit::Set(value) => {
                    let agree = "the schema and to_toml agree";
                    let now = as_value(&self.saved, path).expect(agree);
                    *value = rebase(value, as_value(&base, path).expect(agree), now);
                    put(&mut edits, path, value.clone(), None).expect("the schema is a tree");
                    value.to_string() != now.to_string()
                }
                Edit::Reset(to) => [&self.project, &self.user]
                    .iter()
                    .any(|layer| *to < layer.source && layer.find(path).is_some()),
            }
        });
        value.load(edits.as_item(), &mut Loader::new(Source::Edit, "", &mut self.problems));

        self.value = value;
        let texts = self.texts_of(&self.value);
        let old = std::mem::replace(&mut self.texts, texts);
        self.changes_since(&old)
    }

    /// The values whose text is not the one in `old`. Nothing when `old` is empty, as it is
    /// while the store opens.
    fn changes_since(&self, old: &[String]) -> Vec<Change> {
        let changed = (0..old.len()).filter(|&i| old[i] != self.texts[i]);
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
        let value = as_value(&tree, &entry.path).expect("the schema and to_toml agree");
        put(&mut doc, &entry.path, value.clone(), None).expect("the schema is a tree");
    }
    doc.to_string()
}

fn find<'a>(root: &'a Item, path: &str) -> Option<&'a Item> {
    path.split('.').try_fold(root, |item, key| item.get(key))
}

fn as_value<'a>(root: &'a Item, path: &str) -> Option<&'a Value> {
    find(root, path)?.as_value()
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

/// The text of a file, `None` when there is no file, or why it could not be read.
type Contents = Result<Option<String>, String>;

/// How long a file that has changed must stay the same before a save writes to it.
const SETTLE: std::time::Duration = std::time::Duration::from_millis(50);

/// One value to set in a file, or to remove from it.
struct Write<'a> {
    path: &'a str,
    value: Option<&'a Value>,
    /// The value that the edit started from.
    base: Option<&'a Value>,
}

/// One file and the last good content read from it.
struct Layer {
    source: Source,
    path: PathBuf,
    /// Survives a later failure to read or parse the file.
    doc: Document<String>,
    /// What is wrong with the file as a whole.
    problem: Option<Problem>,
    /// What `doc` or `problem` describes.
    loaded: Contents,
    /// What the last poll found.
    seen: Contents,
}

impl Layer {
    fn new(source: Source, path: PathBuf) -> Self {
        let doc = Document::parse(String::new()).expect("empty text is valid TOML");
        Self { source, path, doc, problem: None, loaded: Ok(None), seen: Ok(None) }
    }

    fn find(&self, path: &str) -> Option<&Item> {
        find(self.doc.as_item(), path)
    }

    fn file_problem(&self, message: String) -> Problem {
        let message = format!("{}: {message}", self.path.display());
        self.problem_at("", ProblemKind::File, message)
    }

    fn problem_at(&self, path: &str, kind: ProblemKind, message: String) -> Problem {
        Problem { source: self.source, kind, path: path.to_string(), line: 0, column: 0, message }
    }

    fn contents(&self) -> Contents {
        match fs::read_to_string(&self.path) {
            Ok(text) => Ok(Some(text)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.to_string()),
        }
    }

    fn poll(&mut self) -> bool {
        let now = self.contents();
        let settled = now == self.seen;
        if settled && now != self.loaded {
            self.take(now);
            return true;
        }
        self.seen = now;
        false
    }

    /// Takes over what was read from the file.
    fn take(&mut self, contents: Contents) {
        self.problem = match &contents {
            Ok(Some(text)) => match parse(self.source, text) {
                Ok(doc) => {
                    self.doc = doc;
                    None
                }
                Err(problem) => Some(problem),
            },
            Ok(None) => {
                let optional = self.source == Source::User && self.doc.raw().is_empty();
                (!optional).then(|| self.file_problem("the file does not exist".into()))
            }
            Err(message) => Some(self.file_problem(message.clone())),
        };
        self.seen = contents.clone();
        self.loaded = contents;
    }

    /// Takes over an outside change before a save. Fails when the file is not fit to be written.
    fn sync(&mut self) -> Result<(), Problem> {
        let now = self.contents();
        if now != self.loaded {
            std::thread::sleep(SETTLE);
            let is_blank = |contents: &Contents| matches!(contents, Ok(Some(text)) if text.trim().is_empty());
            // An editor that is writing the file truncates it first. A file that stays empty is
            // taken over by a poll.
            let emptied = is_blank(&now) && !self.doc.raw().trim().is_empty();
            if emptied || self.contents() != now {
                return Err(self.being_changed());
            }
            self.take(now);
        }
        match &self.problem {
            // The write creates a missing file.
            Some(problem) if self.loaded != Ok(None) => Err(problem.clone()),
            _ => Ok(()),
        }
    }

    fn being_changed(&self) -> Problem {
        self.file_problem("not saved, because another program is changing the file; try again".into())
    }

    /// Makes these changes in the file, each unless it has a problem of its own. Expects
    /// [`sync`](Self::sync) to have succeeded.
    fn write<T: Config + Default>(&mut self, writes: &[Write<'_>], failed: &mut Vec<Problem>) {
        let old = match &self.loaded {
            Ok(Some(text)) => text.clone(),
            // The last good content, whose values are still in force, or nothing.
            _ => self.doc.raw().to_string(),
        };
        let mut text = old.clone();
        for write in writes {
            match self.apply::<T>(&text, write) {
                Ok(new) => text = new,
                Err(problem) => failed.push(problem),
            }
        }
        if text == old {
            return;
        }
        match self.replace(&text) {
            Ok(()) => self.take(Ok(Some(text))),
            Err(problem) => failed.push(problem),
        }
    }

    /// `text` with one change, which is checked to have the effect it should.
    fn apply<T: Config + Default>(&self, text: &str, write: &Write<'_>) -> Result<String, Problem> {
        let Write { path, value, base } = *write;
        let mut doc = parse(self.source, text)?.into_mut();
        let Some(value) = value else {
            remove(&mut doc, path);
            return Ok(keep_line_endings(text, &doc.to_string()));
        };
        put(&mut doc, path, value.clone(), base)
            .map_err(|message| self.problem_at(path, ProblemKind::WrongType, message))?;
        let new = keep_line_endings(text, &doc.to_string());

        let mut problems = vec![];
        let mut read = T::default();
        read.load(parse(self.source, &new)?.as_item(), &mut Loader::new(self.source, "", &mut problems));
        let not_saved = "not saved, because the file would not give this value";
        if let Some(mut problem) = problems
            .into_iter()
            .find(|problem| problem.kind != ProblemKind::UnknownKey && is_at_or_below(&problem.path, path))
        {
            problem.message = format!("{not_saved}: {}", problem.message);
            return Err(problem);
        }
        let read = as_value(&Item::Value(read.to_toml()), path).map(Value::to_string);
        if read.as_ref() != Some(&value.to_string()) {
            let message = format!("{not_saved} but {}", read.unwrap_or_default());
            return Err(self.problem_at(path, ProblemKind::WrongType, message));
        }
        Ok(new)
    }

    /// Writes a file beside the old one and renames it over, so that a crash or a power cut
    /// leaves the old content or the new and never a part. The old file is replaced only if it
    /// still is what was loaded. Something can still change it between that look and the
    /// rename; that takes microseconds.
    fn replace(&self, text: &str) -> Result<(), Problem> {
        let error = |error: io::Error| self.file_problem(error.to_string());
        // Follow a symlink instead of replacing it, unless it points nowhere.
        let path = fs::canonicalize(&self.path).unwrap_or_else(|_| self.path.clone());
        // Opened for writing, because a rename succeeds on a file that may not be written.
        let permissions = match File::options().write(true).open(&path) {
            Ok(file) => Some(file.metadata().map_err(error)?.permissions()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(error(e)),
        };
        // An administrator can open it all the same.
        if permissions.as_ref().is_some_and(fs::Permissions::readonly) {
            return Err(self.file_problem("the file is read-only".into()));
        }
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(error)?;
        }
        let (temporary, mut file) = create_beside(&path).map_err(error)?;
        let written = permissions
            .map_or(Ok(()), |permissions| file.set_permissions(permissions))
            .and_then(|()| file.write_all(text.as_bytes()))
            .and_then(|()| file.sync_all());
        drop(file);
        let replaced = written.map_err(error).and_then(|()| {
            if self.contents() != self.loaded {
                return Err(self.being_changed());
            }
            fs::rename(&temporary, &path).map_err(error)
        });
        if replaced.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        replaced
    }
}

/// A new file beside `path`, under a name that no other process or thread has.
fn create_beside(path: &Path) -> io::Result<(PathBuf, File)> {
    let mut count = 0;
    loop {
        let mut name = path.as_os_str().to_owned();
        name.push(format!(".{}-{count}.tmp", std::process::id()));
        match File::create_new(&name) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => count += 1,
            file => return file.map(|file| (name.into(), file)),
        }
    }
}

/// `new`, which toml_edit wrote with `\n` and without a byte order mark, in the form of `old`.
fn keep_line_endings(old: &str, new: &str) -> String {
    let (mark, old) =
        if let Some(rest) = old.strip_prefix('\u{feff}') { ("\u{feff}", rest) } else { ("", old) };
    // Nor does toml_edit leave the last line without an ending.
    let new = if old.is_empty() || old.ends_with('\n') { new } else { new.strip_suffix('\n').unwrap_or(new) };
    let windows = old.matches("\r\n").count();
    if windows == 0 {
        return format!("{mark}{new}");
    }
    if windows == old.matches('\n').count() {
        return format!("{mark}{}", new.replace('\n', "\r\n"));
    }
    // Mixed endings, which can also be part of a string. The lines before and after the change
    // stay as they were.
    let old: Vec<&str> = old.split_inclusive('\n').collect();
    let new: Vec<&str> = new.split_inclusive('\n').collect();
    let same = |(old, new): &(&&str, &&str)| old.replace("\r\n", "\n") == **new;
    let head = old.iter().zip(&new).take_while(same).count();
    let tail = old[head..].iter().rev().zip(new[head..].iter().rev()).take_while(same).count();
    let lines = [&old[..head], &new[head..new.len() - tail], &old[old.len() - tail..]].concat();
    format!("{mark}{}", lines.concat())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The window between reading a file for a save and renaming the new one over it.
    #[test]
    fn a_file_that_changed_since_it_was_loaded_is_not_replaced() {
        let dir = std::env::temp_dir().join(format!("tyr-config-replace-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("the temporary directory is writable");
        let mut layer = Layer::new(Source::Project, dir.join("config.toml"));
        fs::write(&layer.path, "a = 1\n").expect("writable");
        layer.take(layer.contents());
        fs::write(&layer.path, "a = 2\n").expect("writable");
        let problem = layer.replace("a = 3\n").expect_err("the file changed");
        assert!(problem.message.contains("try again"), "{problem}");
        assert_eq!(layer.contents(), Ok(Some("a = 2\n".into())));
        assert_eq!(fs::read_dir(&dir).expect("it exists").count(), 1, "no temporary file is left");
        layer.take(layer.contents());
        assert_eq!(layer.replace("a = 3\n"), Ok(()));
        assert_eq!(layer.contents(), Ok(Some("a = 3\n".into())));
        fs::remove_dir_all(&dir).expect("nothing else uses it");
    }
}
