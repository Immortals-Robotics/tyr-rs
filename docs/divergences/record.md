# record

### A drawing without options is invisible
- Kind: bug
- TyrSharp: `Common/Debug/Drawing/Options.cs:3` and `Gui/Rendering/DrawableRenderer.cs:163` at 568d84c
- What C# does: draw calls default to `Options options = default`, which is not filled and
  has thickness 0. The renderer then paints nothing for circles, arcs, rectangles, triangles
  and robots (a robot's id text still shows).
- What Rust does: a bare `Color` converts to an outline 10 mm wide, and a style with only a
  fill becomes a stroke for shapes that have no inside.
- Test: `record::emit::the_shortest_call_is_visible`
- Parity: none.

### Labels keep their side when the view is turned
- Kind: design
- What C# does: does not turn anything; the AI works in world coordinates.
- What Rust does: when the module sees the world turned half a turn, draws are turned back
  as they are emitted. Text stays upright, and its alignment moves to the opposite side, so
  a label placed clear of a robot stays clear of it. Plots and logs are not turned: a
  plotted `Vec2` need not be a position (TyrSharp plots a motor's actual and target speed
  as one).
- Test: `record::emit::a_mirrored_module_draws_in_world_coordinates`
- Parity: vectors plotted by the soccer AI have the opposite sign for a team attacking -x.

### Plot names are literals with an index
- Kind: design
- TyrSharp: `Common/Debug/Plotting/Plotter.cs:7` at 568d84c
- What C# does: builds and interns a name such as `Robot 3 velocity` for each sample.
- What Rust does: `plot!("robot velocity"[3], v)`. The name belongs to the call site, so a
  sample carries only the index.
- Parity: series names differ.

### Layers are closures
- Kind: design
- TyrSharp: `Common/Debug/Drawing/Drawer.cs:86` at 568d84c
- What C# does: `BeginLayer` sets a field on a `Drawer` that every thread of the module
  shares, and the name prefix `[debug]` marks a layer as off by default. Draws of a hidden
  layer are still computed and published; only the GUI hides them.
- What Rust does: `record::layer("name", || ...)` is off by default and does not run its body
  until switched on.
- Parity: none.

### Debug items carry no time of their own
- Kind: design
- What C# does: stamps each entry with the wall clock when it is published.
- What Rust does: items belong to a tick, and the tick has the time.
- Parity: compare by tick, not by timestamp.

### A switch belongs to a name and not to a line
- Kind: design
- TyrSharp: `Gui/Data/DebugFilter.cs:18` and `Common/Debug/Meta.cs:12` at 568d84c
- What C# does: identifies a call site by module, layer, file, member and line, and saves the
  viewer's switches under that path. After an edit above a call its switch is gone, or applies
  to the call that is now on that line.
- What Rust does: a site is its file, its kind and its name: the format string of a log, the
  name of a plot or layer, the path of layers and the shape of a draw. The agreed design asks
  for module, path and function; Rust gives a call no function name for free. Calls with the
  same three are one site to a viewer: circles outside of any layer in one file have one
  switch, and the line shown for a site is that of one of its calls. Line and column are not
  part of any site id.
- Test: `record::emit::a_site_is_known_by_its_name_and_not_by_its_line`
- Parity: none.

### A recording is packed while it is made
- Kind: design
- TyrSharp: `Gui/Data/PlaybackSessionManager.cs:247` at 568d84c
- What C# does: writes two files per call site, whose capacity doubles as they fill, and leaves
  them so. The viewer can put a finished session into a zip file, which is off by default, and
  unpacks all of it to a temporary directory to open it. A few matches filled the disk.
- What Rust does: a thread of low priority packs each segment with LZ4 as soon as it is full, in
  blocks of 256 KB, and leaves out its unused space. A viewer of the live or the finished session
  unpacks only the blocks it reads. A match takes less than a fifth of its plain segments. If
  packing fails, the plain segment stays and the end of the run says so.
- Test: `record::session::a_packed_session_reads_like_the_plain_one`,
  `record::session::what_a_packer_left_that_died_does_no_harm`,
  `record::session::sessions_of_the_version_before_can_be_read`
- Parity: none.
