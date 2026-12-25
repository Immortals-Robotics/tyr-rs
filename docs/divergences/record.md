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
