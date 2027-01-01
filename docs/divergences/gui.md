# GUI

`tyr-gui` is designed from the audit of the TyrSharp GUI (linked from `CLAUDE.md`), not
ported from it. All entries are design changes. The audit has the findings behind them; the
TyrSharp paths are at commit 568d84c.

The first part covers the viewer: field, timeline, plots, logs, call-site filter, config
view, message inspector and the list of sessions. The second covers the controls that act
on a running stack: stop and re-arm, the teams' AI switches, control by hand, the bench
tool, config edits and call-site switches.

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
  faded with a notice that names it, and after 2 s it is not drawn. The bottom row shows
  each module's rate or how long it has been silent, as far as the names of the robots held
  by hand leave room, and plot values that old are greyed.

### Replay shows recorded data only
- Kind: design
- TyrSharp: `Gui/Views/FieldView.cs:49,316`, `Gui/Views/ConfigsView.cs`
- What C# does: during replay the field lines, the config values and the robot glyph style
  are the live ones.
- What Rust does: field geometry, robots and ball come from the recorded world frame at the
  cursor, and the config pane shows the recorded schema and the values as they were at the
  cursor, with the changes around it.

### A ball in the air is lifted off its shadow
- Kind: design
- TyrSharp: `Vision/Vision.Drawing.cs:35`
- What C# does: the ball is a circle at its spot on the ground that grows with its height.
- What Rust does: a ball in the air is drawn larger and up the screen from its shadow, by half
  its height, with the rest of its way to the ground and a cross in a circle where it lands next.
  The way is what `base::ball` predicts from the recorded ball, so it is as good as vision's
  estimate at the cursor: early in a chip the landing point still moves. A lost ball has none.

### Call sites are hidden in the viewer, by a stable id
- Kind: design
- TyrSharp: `Gui/Data/DebugFilter.cs`
- What C# does: one tree switches emitting on and off, keyed by absolute path and line and
  stored in `user.toml`, and `[debug]` layers are only off once the window has been shown.
- What Rust does: hiding is the viewer's own state, kept with its settings and keyed by the
  recorder's site id (file relative to the workspace, kind and name), and it applies to
  drawings, plots and logs separately. Whether a site emits at all is the stack's setting
  and its declared default; a second column of the tree changes it over the control socket,
  and shows what the session recorded of it at the cursor, whoever switched it.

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

### The look
- Kind: design
- TyrSharp: `Gui/Backend/Style.cs`, `Gui/Backend/FontRegistry.cs`, `Gui/Backend/DefaultLayout.cs`
- What C# does: the zinc theme, Inter, JetBrains Mono and the Font Awesome icons, on nearly
  every tab, button and row.
- What Rust does: the same palette, fonts and default places of the panes, from one file
  (`theme.rs`). Colours have a meaning that is the same in every pane. An icon stands alone
  only on a button of a toolbar and as the level of a log line, with a hint, and beside its
  word elsewhere. The text of a
  chosen button is never in a colour that cannot be read on it. There is one cross for each
  group of tabs, so that a tab does not change its width when it comes to the front.
- The frame rate is not shown: the window is drawn only when something changed.

### Panes in windows of their own
- Kind: design
- TyrSharp: `Gui/Backend/ImGuiController.cs:32`
- What C# does: ImGui's docking with viewports. A panel that is dragged out of the main window
  becomes a window of the system, and can be docked again anywhere.
- What Rust does: the same, by hand (`dock.rs`, `layout.rs`), because `egui_tiles` knows only one
  window. A tab, or the bar of a whole group, is dragged out of its window and gets one of its
  own, or joins the window it is dropped on; a button beside the tabs does it without dragging.
  Every pane keeps its place in the main window, hidden, and comes back there when its window is
  closed. The windows are saved with the layout. Of two windows over each other a tab goes to the
  one that had the focus last: which is in front no system says. Over the window it comes from a
  tab stays in that one, also if another lies over it.
- A window comes or goes a moment after the click, so that the second click of a double click hits
  nothing that was under it.
- Every window has STOP, Esc and the other keys that work everywhere, and says at its bottom that a
  stop is set, that the halt override is on and who is held by hand. Re-arm, Give all back and Take
  over are in the main window only, so each has one place.
- All windows are drawn in one frame, the main one's. While that is minimized robots held by hand
  are let go of and halt, because the frames come at no steady rate and what gives the robots back
  is not to be seen. The same happens when no window is to be seen at all, and it can happen when
  a window takes long to open.
- The bench needs the focus of the window it is in, and not of any of them.
- No window waits for the screen when it presents a frame, or two of them would halve the rate.
  `app::Pace` spaces the frames instead. On X11 without a compositor a picture may tear.
- On Linux the GUI uses X11 where there is one, also on a Wayland desktop. Wayland tells no program
  where its windows are, and stops asking for frames of a main window that is covered, which would
  freeze the others and their STOP. Without X11 every pane stays in the main window.
- Not tried: two screens of different scale, macOS, Windows, a Wayland desktop.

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
  directories the viewer removes are those it had written into the temp directory itself: the
  made-up sessions of `--demo`, tries of a play and replays.

## Controls of a running stack

### A stop that latches, and wins
- Kind: design
- TyrSharp: `Gui/Views/RobotDebugView.cs:412-422`
- What C# does: the halt of the bench window is undone by the next stick movement, and the
  AI's next command replaces it. Manual mode never looks at the referee.
- What Rust does: STOP is always on the screen and on Esc, acts on the stack the window is
  connected to whatever the screen shows, and stays set until the Re-arm button names that
  very stop. No pane can lift it. Re-arm has a place of its own in the bottom row,
  where nothing else ever is, and does nothing for the first second after a stop came up, so
  a click that was aimed at another button when the stop was set lifts nothing. Every other
  part of that row has its place too, and what the window has to say besides lies over the
  panes, so nothing moves a control under a click.
- Esc is not the stop while it has something to leave first: a text field, an open menu or a
  pick on the field (which is taken back after 20 s without an answer). The row says which
  it is at that moment; the STOP button always stops.
- A stop is the one request that is not given up when the connection fails or there is none:
  STOP and Esc are taken whenever the window looks for a stack. The stop goes ahead of
  everything that waits, and to the next connection for up to 5 s. A stack that stopped
  answering may only hang, so its connection is kept and the stop is written to it, where
  the stack finds it first when it wakes. Until a stack has answered, the row says that the
  stop is not confirmed, and a notice says so when it is given up. A stop that was asked for
  as the window closes is still sent.
- A demo plays a stack of its own inside the window, and STOP then stops only that. The menu
  does not start a demo while a real stack is connected. For as long as the demo runs the
  top bar says DEMO STACK, the button is STOP DEMO, and its stop reads DEMO STOPPED and that
  no robot hears it. Closing the demo looks for a real stack again.

### One owner per robot, shown
- Kind: design
- TyrSharp: `Gui/Views/ManualControlView.cs`, `Gui/Views/RobotDebugView.cs`
- What C# does: manual mode halts every other robot of the team without saying so, the
  bench window sends to the robot beside the AI over a socket of its own, and no window
  shows who commands a robot.
- What Rust does: a robot is taken from the AI one at a time, by an order (the AI's skills
  carry it out) or on the bench (a raw command, no vision needed); the rest play on. Both go
  through the stack's arbiter. The Robots pane shows for every robot who owns it and, when
  it halts although its owner did not ask for that, why. It reads this from the recording,
  so a replay shows it too.

### Held robots need a window that is drawn
- Kind: design
- TyrSharp: `Gui/Views/RobotDebugView.cs`
- What C# does: commands are sent from the window's draw code, so hiding the tab stops them
  with no final halt, and selecting another robot hands it the current velocity.
- What Rust does: the window says in every frame what it holds, a thread repeats that to the
  stack, and orders that were not renewed for 100 ms are not repeated. A window that hangs,
  is hidden or is closed lets go, and the stack halts those robots. From the last frame to
  the halt it takes at most those 100 ms, then the stack's `shell.safety.manual_timeout`
  (200 ms by default, 2 s at most), then one tick: 310 ms by default.
- Nothing comes back by itself. Robots that were let go stay with the hand and halted; they
  do not return to the AI. When the window is drawn again it holds nobody and says so:
  a person who did not see the robots for a while decides anew. The same holds for a machine
  that slept, which the clock on the wall shows.
- A window that was closed, was not drawn or lost its connection leaves its robots halted.
  Any window, itself included, shows them as left by hand and offers two things in the bottom
  row: Take over, which holds every one of them from this window as it was (standing still,
  or on the bench and halted), and Give all back to the AI. Until one of the two is done no
  robot can be taken by hand. The stack refuses the orders of a new holder that leave one of
  them out, so none goes back to the AI without a word. Who is held is what the stack says in
  its status and in its answers, so it does not depend on what the screen shows. Taking over
  needs a live view all the same: where each robot stands is read from the recording. While
  another window commands the robots both buttons are off, because the stack would refuse
  them.
- Orders belong to one connection: a stack that restarts is not handed what the one before
  held, and orders the stack refuses, because another window holds robots, are dropped and
  not tried again. The window says which robots it does not hold any more.
- An edited order does nothing until Send. The bench command is built from the input of the
  frame: keys and the kick button act only while they are held down and the pane has the
  focus, and a bench robot that is not tended is halted until that halt is released. HALT
  and its release are two buttons at two places. Command state is per robot, and robots of
  one team are held at a time.

### The gamepad works a robot on the bench, and can only stop the rest
- Kind: design, and a bug
- TyrSharp: `Gui/Views/RobotDebugView.cs:374-425`, `Gui/Views/GameControllerView.cs:698-718`
- What C# does: moving a stick, pulling a trigger, A and B lift the halt that Start or the
  window set. The first command after switching it on, or after choosing another robot, is
  whatever the sticks say. When the gamepad is unplugged nothing more is sent, not even a
  halt. While the robot's window does not have the focus, A shoots and also sends the referee's
  FORCE_START. The right stick turns the robot to the left when it is pushed to the right:
  `targetAngle = rightX * 90`, and angles count to the left. A diagonal is up to 1.4 times as
  fast as the set speed.
- What Rust does: the sticks, the triggers, A and B are one more input of the bench, under all
  of its rules, and a person switches them on for one robot. Then nothing happens until the
  gamepad was let go once. HALT, the emergency stop, a window without the focus, another robot
  or a gamepad that is unplugged switch it off, and only clicks switch it on again. Pushed to
  the right the robot turns to the right. The speed is that of the keys, 500 mm/s at first.
- Start is the emergency stop and nothing else, whether or not the gamepad drives, also
  while a text is typed or a menu is open. The thread that reads the gamepad hands it to the
  connection itself, so it does not wait for a window that is hidden or hangs. Nothing on the
  gamepad re-arms.
- A gamepad whose radio is lost looks to the system like one that is held still, for as long as
  it takes to notice. So it is switched off when nothing on it changed for 5 s while it was not
  let go. A stick or a trigger that is held at its end for that long ends the same way.
- The referee's commands are not on the gamepad.
- Test: `a_gamepad_drives_only_where_it_was_switched_on_and_lifts_no_halt_or_stop`,
  `a_gamepad_does_nothing_until_it_was_let_go_once`,
  `start_stops_without_a_frame_whenever_it_goes_down`

### The region that vision looks at is placed on the field
- Kind: design
- TyrSharp: `Vision/Vision.cs:17`
- What C# does: a value in the config window ignores one half of the field, and the field does
  not show it.
- What Rust does: the ROI button of the field pane opens the controls of `vision.roi`. While it
  is in force the rest of the field is dimmed, the button has its colour and a line says so,
  also in a recording and with the controls closed. It is dragged by its sides, corners and
  middle, only while the controls are open, so that moving the view cannot move it. A drag is
  sent where it ends and not on the way, where a side can pass over robots. It is a config
  value like any other, saved from the config pane. A side at the wall is written as one far
  beyond it, because a ball in the air is seen past the walls. Esc stays the emergency stop
  during a drag.
- `panes::field::grab` does the dragging and knows nothing of regions.

### The strategy maker is a pane

- C#: TyrSharp has no scripted free kicks. The C++ stack had them, drawn in a separate WPF program
  (`Immortals-Robotics/Startegy`), exported as a protobuf file and sent to the running AI over UDP.
- What Rust does: the pane `Plays` edits `soccer.plays` in the configuration file. A stack that
  runs with that file takes a save over by itself, as with any other change of the file. The pane
  says so when the running stack uses other plays than the file has.
- Everything on the field can be dragged: the points of a run, the target of the kick, the area
  that the play is for, and the ball. No point can be put where the rules or the walls forbid it,
  and mistakes are marked while they are made. The old program had one number per waypoint for time
  and one for speed, and the AI ignored most of them. Here the times follow from the way, and the
  timeline shows them.
- The playback has two sources. "As drawn" moves the robots as `playbook::timing` works it out,
  with the profile and the kicker delay of the same file. "As tried" is a run of the real AI in the
  simulator: the pane starts `tyr try`, the program beside its own, and reads its recording. The
  GUI still links neither the AI nor the simulator.
- Edits that were not saved are kept in the GUI's settings and are there again in the next window.
  When the plays in the file were changed by somebody else since the edits began, the pane says so,
  and a save that would overwrite a change that was not shown yet is refused.
- The names and defaults of the values that the pane reads are guarded by a test in
  `soccer/src/cfg.rs`.

### A replay with the changed AI starts at the cursor
- Kind: design
- TyrSharp: `Gui/Views/SslLogPlayerView.cs`
- What C# does: a league log can be played into the running stack from any moment, but the AI
  goes on with whatever state it had before, and nothing compares what it does with what it did.
- What Rust does: "Replay from here" runs `tyr replay --from`, the program beside the GUI's own, so
  after a change of the AI that program is built and the button pressed again. The original stays
  open. The result is shown at the same moment and its times count from the start of the original,
  so R goes back and forth between the two without anything else moving. A replay is short: a moment
  or a zoom that it does not have is cut to what it has, and is back with the original. The bar says
  how many outputs differ and goes to the first one.
- Who went back to live while the replay was still running stays there, and gets to it with R.
- The configuration is the recorded one, with every change that was made while the stack ran, or the
  file as it is saved now. That one is the file that the pane `Plays` names, with the `user.toml` of
  this machine on top, as for a stack that starts now. A new default in the code shows only where
  neither file has the value. Which teams play, and when they tick, is always as recorded. A replay
  of a try gets the plays of the file, not the one that was tried.
- The original can be a session that is still being recorded. A replay of a replay does not exist:
  the button always takes the original.
- The new AI runs from the last snapshot, up to 2 s before the cursor. So what it does at the cursor
  can come from a decision that it made in those 2 s.
  Vision and each team have snapshots of their own, so one of them can begin up to 2 s after another.
  Until then its lane in the timeline is red, as for any stream that is silent.

### Controls act on what is shown only when that is now
- Kind: design
- What C# does: config edits, manual control and the bench act on the live stack while the
  windows around them show a replay.
- What Rust does: a control that acts on what the screen shows (a point of the field, a
  displayed config value, a call site) is enabled only while the session on the screen is
  the one the connected stack records and the cursor follows it. Otherwise it is greyed out
  and says why. The stop, the teams' AI switches and Give all back work whatever is shown.

### The simulator's pane runs our own simulator, and works any

- Kind: design
- What C# does: `SimulatorView.cs` manages grSim: it looks for its binary, starts it, writes its
  settings and ends it when the window closes. Pause has no way back but a number, and the speed it
  shows is the one that was asked for.
- What Rust does: the pane starts the workspace's `sim`, the program beside its own, and shows what
  it prints. Vision goes to where the running stack listens, so one press gives a stack its robots.
  The names of its presets are read from `sim presets`, so that no second list can be out of date.
  grSim and others are not started. But whatever answers the league's protocol at the stack's
  `shell.network.simulator.control` can be paused, slowed and told where the ball and the robots
  are, also when it was started elsewhere.
- Only a program that this window started is ended by it. One that is found is left alone.
- The speed on the screen is one that the simulator has taken. The protocol cannot ask for it, so of a
  simulator that was found it says that it does not know.
- Ball and robots are put with one click on the field, from the pane or from the field's own menu,
  or with numbers. These controls work also while the view is not live: they are about the simulator,
  and a real robot never hears of them.
- Vision and tracker go to the addresses of a real game, where the stack and the game controller
  listen. Therefore they stay on this machine unless "This machine only" is switched off (`sim run
  --loopback`): nobody else at a venue gets to see a game that is not played.

### The game controller's pane referees only on this machine

- Kind: design
- What C# does: `GameControllerView.cs` downloads the league's program, starts it, and has the
  referee's commands and the teams' requests. Starting one deletes the match it had saved, and
  closing the window ends it also when it was only connected to. A click on a command goes to
  whatever host is configured. A download or a connection that fails says little, and what the
  program prints is thrown away. Commands are on the gamepad too.
- What Rust does: the pane downloads the newest release with the system's `curl`, keeps it in the
  GUI's data directory, and starts it there with the addresses of the running stack. It shows what
  the program prints, and ends only one that this window started.
- A match that was saved goes on, but halted: the first thing that a program started here is told
  is HALT, however long it takes to start. Until then it says again what it said last. A new match is
  asked for twice.
- One that is started here goes on by itself only after "By itself" is switched on. The league's
  program has that on, and without a tracker it knows of nothing in the way: two seconds after STOP, or
  ten if it was halted before, it starts the game with nobody having clicked.
- What the referee says stays on this machine unless "This machine only" is switched off. The program
  has no switch for that. So it sends to the GUI, which passes it on over loopback (`gc::program::Relay`).
- One can look at a game controller on another machine, but not referee there: at a venue that is a
  real match. A team can be spoken for there (timeout, keeper and so on), once it is switched on.
  A click is for the host that was on the screen, and is dropped when another one was chosen since.
  Another host is chosen only with Enter, so that a click on HALT beside the open field is not lost.
- This window takes both teams' places at a game controller on this machine, from the moment that
  the pane is first shown. There is one place for each team; the reason is shown when it is taken.
- The list of next steps comes from the game controller and changes by itself. It is always as high,
  so that nothing below it moves, and for half a second after a change a click on it does nothing.
  The command that is due is sent as the one that the button says, and not as "the next one".
- No referee's command is on the gamepad: a hand that drives one robot must not start all of them.
- Cards, goals and names are left to the game controller's own page, which a button opens.

## Known limits

- The controls need a stack that records: without a recording the screen cannot show what
  the stack does, and only the stop, the AI switches and Give all back are offered.
- The stack does not record which config edits wait for a save. The config pane works it
  out from the recorded changes; a reset that waits for a save is not seen.
- A machine that sleeps stops the stack with it. Robots that the AI plays go on when it
  wakes; only the ones held by hand are halted for it.
- The directory a demo writes to stays behind when the viewer is ended by a signal.
- The stack reports its recording directory in 256 bytes. A longer path is cut, the screen
  is then never taken for the stack's session, and only the stop, the AI
  switches and Give all back work.
- A notice lies over the top right corner of the panes for 12 s or until it is closed, and
  covers what is under it. It stays while the pointer is on it.
- In the dialog that lists what a save writes, the file column goes by where a value is
  declared to belong; the stack writes a value that the per-machine file overrides to that
  file.
- The plays are drawn and tried on the field of division A, whatever field the stack sees.
- The play as it is drawn has no opponents and no robot in another one's way. Only a try shows
  those.
- A try leaves a recording of 64 MB in the directory for temporary files. The one that is shown,
  and each that was opened in the field pane, stay until the window is closed, or for good when
  it is ended by a signal.
- "Replay from here" does not use `--watch`, so each change needs a press of the button. Edits of a
  running stack's configuration that were not saved are not in a replay with the file.
- A replay takes 64 MB or more in the directory for temporary files. The last one is kept until the
  window is closed, or for good when it is ended by a signal.
- The file with the plays is opened from the directory that the GUI was started in, not from the
  stack's. Its name is a button in the pane, which opens another file.
- One gamepad is used at a time, the first one found. Its buttons cannot be assigned. On
  Windows and macOS a flight stick or a wheel with ten buttons or more can be taken for one:
  unplug it.
- On Windows a gamepad is heard only while a window of the GUI has the focus, Start included.
  On Linux it has to be one that the kernel knows as a gamepad (`/dev/input/js*`). One that has
  no driver of its own there can have its buttons in another order, so that Start is another
  button: try it before counting on it. The help and the button's hint say so.
- On Windows and macOS only changes are reported. A stick that is pushed already when the
  gamepad is connected counts as let go until it moves.
- A game controller that the GUI started goes on when the GUI is ended by a signal, as a simulator
  does. If it was for this machine only, nobody passes on what it says any more, so the stack loses the
  referee and halts. End it by hand.
- The download of the game controller was tried only against a made-up server: GitHub's release pages
  cannot be reached from where this was written. Nothing checks the program but the encryption of the
  connection, as the league publishes no checksums with it.
- A simulator that the GUI started goes on when the GUI is ended by a signal. The next window
  finds it and cannot end it.
- An answer of the simulator that comes more than 0.3 s late is lost, and the notice then says that
  nobody answered although the ball was moved.
- A paused simulator sends no vision, so what is put on the field shows when it goes on.
- Not tried with a real gamepad: the tests and a look on screen used a made-up one, on Linux.
- Not tried with real robots, a radio, real vision or a real referee, nor on Windows or
  macOS, nor with two windows on one stack (a second client was a test program).

- The index of plots and logs is built by walking every tick once and is kept in memory, so
  it grows with the session: about 300 MB for an hour of the demo's four streams (1.35
  million records, 4.3 million log lines, 10 million plot samples), indexed in about 3 s.
  The recording has no plot or log records of its own; an index file beside a closed
  session is the next step if this becomes too much.
- A session is opened on the UI thread: 0.12 s for that hour with a warm file cache.
- A table of more than about a million rows scrolls in steps of several pixels, because the
  scroll offset is an `f32`.
- One record with a wild timestamp stretches the timeline's range; nothing detects it.
