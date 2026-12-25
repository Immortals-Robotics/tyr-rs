# config

TyrSharp paths are at commit 568d84c. The bugs were found and checked by reading the code;
the C# was not run for them.

### Config is a snapshot, not statics
- Kind: design
- TyrSharp: `Common/Config/Configurable.cs`, `Common/Config/Registry.cs`
- What C# does: values are static properties that the file watcher thread assigns, also in the
  middle of a tick.
- What Rust does: a value is a field of a plain struct. A tick reads one immutable copy.
- Parity: none

### Applying and saving are separate
- Kind: design
- TyrSharp: `Common/Config/Storage.cs:180`, with the delay at `:18`
- What C# does: every change is written to the file 0.2 s later.
- What Rust does: an edit is live at once and is written only by an explicit save.
- Test: `config::tests/store.rs::save_changes_one_value_and_nothing_else`
- Parity: none

### Some values wait for a restart
- Kind: design
- TyrSharp: `Common/Config/Configurable.cs:179`
- What C# does: every value changes while the stack runs, also one that is read only at startup,
  which then differs from what the stack does.
- What Rust does: a value tagged `restart` is changed in the store and the file, and the modules
  keep the one from startup until the process restarts.
- Test: `config::tests/store.rs::modules_keep_the_startup_value_of_a_restart_field`
- Parity: none

### Values are checked and written differently
- Kind: design
- TyrSharp: `Common/Config/ConfigEntry.cs:56`, `Common/Config/TomlMappers.cs`
- What C# does: a duration is a number of seconds, a point is `{ X, Y }`, an address is
  `{ Ip, Port }`, per-robot values are an array, and nothing has a range. NaN and infinity are
  accepted.
- What Rust does: a duration has a unit (`"300ms"`), a point is `[x, y]`, an address is
  `"ip:port"`, per-robot values are a table by robot id. A value outside its `range`, or not
  finite, is reported and not used.
- Test: `config::tests/derive.rs::bad_values_are_rejected_whole_and_reported`
- Parity: the converter for `config.toml` has to translate these forms.

### A file that does not parse is overwritten
- Kind: bug
- TyrSharp: `Common/Config/Storage.cs:64` and `:149`
- What C# does: the constructor calls `Load` and then `Save`. After a failed load there is no
  document, so `Save` starts from an empty one and replaces the file with the defaults. One
  typo loses every tuned value (31 in a test made for the GUI audit). A single value of the
  wrong type is replaced by its default the same way.
- What Rust does: opening writes nothing, and a save refuses a file that does not parse.
- Test: `config::tests/store.rs::a_broken_file_is_never_written`, `opening_writes_nothing`
- Parity: none

### Unknown keys in a known table are deleted
- Kind: bug
- TyrSharp: `Common/Config/Registry.cs:144`
- What C# does: a save replaces each table it owns by a new one that holds only the entries it
  knows, so a misspelt or retired key disappears without a word, and so do the author's own
  comments.
- What Rust does: an unknown key is reported and stays. A save touches only the values edited.
- Test: `config::tests/store.rs::save_changes_one_value_and_nothing_else`
- Parity: none

### An override in the other file is ignored
- Kind: bug
- TyrSharp: `Common/Config/Configurable.cs:179`
- What C# does: a file is read only for the entries of its own storage type. A project value
  placed in `user.toml` has no effect, and nothing says so.
- What Rust does: any value can be set in either file, and the per-machine file wins.
- Test: `config::tests/store.rs::layers_overlay_in_order`
- Parity: a `user.toml` that holds project values gives different values.

### Removing a key keeps its old value
- Kind: bug
- TyrSharp: `Common/Config/Configurable.cs:180`
- What C# does: a reload skips an entry that the file does not have. When a key is deleted
  while the stack runs, the old value stays in force and the next save writes it back.
- What Rust does: each reload starts from the defaults, so the value is a function of the
  files and the pending edits only.
- Test: `config::tests/store.rs::reload_reports_what_changed`
- Parity: none

### An older file is not reloaded
- Kind: bug
- TyrSharp: `Common/Config/Storage.cs:74`
- What C# does: a changed file is ignored when its modification time is not later than the
  last read, as after restoring a backup that keeps its time (`cp -p`).
- What Rust does: the text is compared, so any difference counts as a change.
- Test: `config::tests/store.rs::a_restored_older_file_is_reloaded`
- Parity: none
