# GUI

`tyr-gui` is designed from the audit of the TyrSharp GUI (linked from `CLAUDE.md`), not
ported from it. All entries are design changes. The audit has the findings behind them; the
TyrSharp paths are at commit 568d84c.

This file covers the viewer: field, timeline, plots, logs, call-site filter, config view,
message inspector and the list of sessions. The controls that act on a running stack
(manual control, config edits, stop and re-arm, the bench tool) add their entries when they
are built.

### A separate process that only reads
- Kind: design
- TyrSharp: `Gui/Program.cs`
- What C# does: the GUI process is the stack. It creates the module runners, and an
  exception in a window stops the robots.
- What Rust does: the viewer opens a recorded session read-only, whether its writer is
  still running or not, and links no module crate. Every record and every file is treated
  as untrusted: a damaged one ends a walk or shows a notice, never a panic.

### One time cursor
- Kind: design
- TyrSharp: `Gui/Views/PlaybackControl.cs`, `Gui/Views/SslLogPlayerView.cs`
- What C# does: six windows follow the playback control, six show live state whatever it
  says, and the league log player has a transport of its own.
- What Rust does: one cursor and one transport (follow, pause, play at a speed, step by a
  chosen module's ticks). Every pane shows the session at the cursor. What a pane shows
  of the time after it is marked as such: later log lines and config changes are dimmed.
  The timeline and the use counts of the call-site filter are about the whole session. The
  status line always says whether the cursor is live, behind live, or in a recording.

### The age of what is shown
- Kind: design
- TyrSharp: `Gui/Views/FieldView.cs`
- What C# does: the last frame of a module that stopped is drawn for ever, with nothing
  that says so.
- What Rust does: a stream whose newest tick is older than 250 ms at the cursor is drawn
  faded with a notice that names it, and after 2 s it is not drawn. The status line shows
  each module's rate or how long it has been silent, and plot values that old are greyed.

### Replay shows recorded data only
- Kind: design
- TyrSharp: `Gui/Views/FieldView.cs:49,316`, `Gui/Views/ConfigsView.cs`
- What C# does: during replay the field lines, the config values and the robot glyph style
  are the live ones.
- What Rust does: field geometry, robots and ball come from the recorded world frame at the
  cursor, and the config pane shows the recorded schema and the values as they were at the
  cursor, with the changes around it.

### Call sites are hidden in the viewer, by a stable id
- Kind: design
- TyrSharp: `Gui/Data/DebugFilter.cs`
- What C# does: one tree switches emitting on and off, keyed by absolute path and line and
  stored in `user.toml`, and `[debug]` layers are only off once the window has been shown.
- What Rust does: hiding is the viewer's own state, kept with its settings and keyed by the
  recorder's site id (file relative to the workspace, kind and name), and it applies to
  drawings, plots and logs separately. Whether a site emits at all is the stack's setting
  and its declared default; a second column of the tree changes it over the control socket,
  and shows what this window sent, because the stack does not report its switches.

### A config edit is applied at once and saved only on request
- Kind: design
- TyrSharp: `Gui/Views/ConfigsView.cs`, `Common/Config/Storage.cs`
- What C# does: an edit is written to the project file 0.2 s later, so every experiment lands
  in the committed file; lists cannot grow or shrink, and null values cannot be edited.
- What Rust does: an edit goes to the running stack and comes back through the recording. A
  file is written only from a dialog that lists every edit it knows of, with its old value
  and the file it goes to. Every kind of value has an editor. Editing needs a view that
  follows the stack's own session; anything else is read-only and says why.

### Logs in time order
- Kind: design
- TyrSharp: `Gui/Views/LogView.cs`
- What C# does: the journal lists history in arrival order per frame, which is not time
  order across modules.
- What Rust does: the index releases a log line only when every running stream has passed
  its time, so the history is in time order while a session is still being written. The
  pane shows the history, the lines of the tick at the cursor, or one row per distinct line
  with a count.

### Plots keep their spikes
- Kind: design
- TyrSharp: `Gui/Views/PlotView.cs`
- What C# does: a plot shows the first sample of each bucket, so a one-tick spike is
  usually dropped, and there is one plot per call site.
- What Rust does: a line is decimated to the minimum and maximum of each pixel column.
  Any series can be put into any plot, and all plots share the time window, which follows
  the cursor.

### One instanced draw call for the field
- Kind: design
- TyrSharp: `Gui/Rendering/DrawableRenderer.cs`
- What C# does: 13 drawing overloads build ImGui draw lists on the CPU for every frame,
  again when nothing changed (`Gui/Runner.cs:172`).
- What Rust does: every shape is one instance of one quad whose fragment shader evaluates
  the distance to the outline. The instance buffer is rebuilt only when the tick at the
  cursor, the filter or the data changes; moving the camera uploads nothing.

### Widgets written once
- Kind: design
- TyrSharp: `Gui/Views/*.cs`
- What C# does: the search bar exists five times, the time format six times, the sorted
  table three times, and the transport twice.
- What Rust does: `widgets::search`, `widgets::table`, `widgets::icons`, `timefmt` and
  `transport` are each one set of plain functions over plain state that every pane uses.

### Keyboard
- Kind: design
- What C# does: F fits the field; nothing else has a key.
- What Rust does: play and pause, follow, step by tick and by second, start and end, speed
  and open have keys, listed under Help.

### The viewer deletes no recording
- Kind: design
- TyrSharp: `Gui/Data/PlaybackSessionManager.cs:254,309`
- What C# does: sessions are compacted automatically, which can delete one that another
  process is writing, and delete asks no confirmation.
- What Rust does: the sessions pane lists and opens. Pruning old sessions is the stack's
  job (`shell.max_sessions`), which skips a session that is open for writing. The only
  directories the viewer removes are the made-up sessions that its own `--demo` wrote into
  the temp directory.

## Known limits

- The index of plots and logs is built by walking every tick once and is kept in memory, so
  it grows with the session: about 300 MB for an hour of the demo's four streams (1.35
  million records, 4.3 million log lines, 10 million plot samples), indexed in about 3 s.
  The recording has no plot or log records of its own; an index file beside a closed
  session is the next step if this becomes too much.
- A session is opened on the UI thread: 0.12 s for that hour with a warm file cache.
- A table of more than about a million rows scrolls in steps of several pixels, because the
  scroll offset is an `f32`.
- One record with a wild timestamp stretches the timeline's range; nothing detects it.
