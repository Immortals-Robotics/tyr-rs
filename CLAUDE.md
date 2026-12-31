# CLAUDE.md

Guidance for anyone, human or agent, writing code in this repository.

## What this is

The Immortals RoboCup Small Size League stack in Rust: vision filtering, referee handling,
navigation, the soccer AI, and the shell that connects them to cameras, the game controller
and the robots. It is a ground-up rewrite of TyrSharp (C#, `Immortals-Robotics/TyrSharp`),
which is the reference for intended behaviour and plays no more matches.

The agreed design documents:

- Architecture: https://claude.ai/artifact/DXoLoDWiRe4sWWwDqQ3fPP
- Dependencies: https://claude.ai/artifact/6NaBHAREMWq5xmiyhhfNgS
- TyrSharp GUI audit (what the stack must offer the GUI): https://claude.ai/artifact/PLyxpxcpgGpWdf7Z5XxWSK

## Commands

```sh
cargo build                               # whole workspace
cargo test                                # all tests
cargo test -p base angle                  # one crate, tests matching "angle"
cargo clippy --workspace --all-targets    # CI fails on any warning
cargo fmt --all
cargo run -p tyr-gui -- --demo            # the GUI on a made-up live session and stack
cargo run -p tyr -- try --play <name>     # one free kick with a play, in the simulator
cargo run -p tyr -- replay PATH --check   # a recording again; --from and --to (s) take a part of it
cargo run -p tyr --features hot-reload    # a stack that takes over the AI when it is built again:
cargo build -p soccer-hot                 #   this builds it
BLESS=1 cargo test -p proto --test drift  # regenerate the committed protobuf code
```

CI runs fmt and `cargo deny check` on Linux, and clippy with `-D warnings` and the tests on
Linux and Windows. macOS costs ten times as much, so it runs only when the workflow is started
by hand (Actions, "Run workflow"); run the tests on a Mac before merging what touches `io`,
`record` or `tyr`.

## The one rule

Every module (vision, referee, nav, soccer) is plain data plus one deterministic step
function. Sockets, clocks, threads and files live in the shell (`io`, `tyr`).

```rust
pub fn tick(state: &mut State, input: &Input, cfg: &Config, jobs: &mut Jobs, out: &mut Output);
```

- Time is data. A module sees only the timestamp and `dt` in its input. Hysteresis is a
  `Duration`, never a tick count.
- Randomness is state: a seeded generator in the module state, a stream per planner job.
- Same inputs give the same outputs on the same binary, single-threaded or not.
- No allocation inside a tick. State has fixed capacities, scratch data is on the stack or in
  the state, and a test with the counting allocator in `testkit` checks it.

The same module code runs under three drivers: live (sockets, real time), replay (a
recording, recorded time) and the in-process simulator (virtual time).

## Crates

| Crate | Holds | May depend on |
|---|---|---|
| `base` | time, ids, `Angle`, geometry, containers, messages, record schema, maths | `macros`, glam |
| `macros` | `#[derive(Config)]`, `#[derive(Record)]` | syn, quote |
| `config` | `Config` trait, TOML storage, reload, schema | base, macros, toml_edit |
| `record` | draw, plot, log, per-thread buffers, the recording store and reader | base, memmap2, lz4_flex, libc |
| `proto` | league protobuf types, robot link protocol | prost |
| `jobs` | parallel-for over a fixed worker pool | nothing |
| `guard` | a panic in a tick or a planner job as a value | nothing |
| `testkit` | allocation counter, bench harness, float compare | nothing |
| `io` | sockets, wire-to-internal conversion, robot link, log reader | base, proto, config, record |
| `tyr` | drivers, thread wiring, CLI | all of the above |
| `hot`, `soccer-hot` | the AI behind a table of functions, and the library that a `hot-reload` build of `tyr` loads | soccer, base, config, record, jobs, guard |
| `playbook` | the plays for our free kicks: what one is, what is wrong with it, the kick it needs | base, config |
| module crates | `vision`, `referee`, `nav`, `soccer` | base, config, record, jobs (soccer also nav and playbook) |
| `sim` | the simulator: robots, ball and cameras in SI units and `f64`, and `sim::adapter`, its face in the stack's units | base, config |
| `sim-net`, `sim-cli`, `sim-logtool` | the simulator's league protocols over UDP, its binary, and the tool that fits it to recorded games | sim, proto, io, base, config |
| `tyr-gui` | the viewer, the controls of a running stack and the editor for plays | base, config, record, io, playbook, the egui crates |

`tyr-gui` never links a module crate or `tyr`; `io` is for `io::control`, its socket to the
stack. To try a play it starts `tyr try`, and to replay from the cursor `tyr replay`, the
program beside its own (`tyr_gui::tyr`). The Simulator pane runs `sim` the same way
(`tyr_gui::service`) and speaks to it over `io::sim_control`; the Game controller pane does so with the
league's program over `io::gc` and `io::rcon`. It is not part of the deterministic stack, so it uses
std maths, threads and clocks freely, and the no-allocation rule does not apply to it. Shared
widgets are plain functions in `tyr_gui::widgets`; a pane is a `State` struct and `ui`, `save`
and `load` functions.
Colours, fonts and spacing come from `tyr_gui::theme`, signs from `tyr_gui::widgets::icons`: no pane
names a colour by its numbers.
Only `tyr_gui::link` touches the control socket: a pane sends through `Cx::stack`, and a
control that acts on what the screen shows is enabled only while `Cx::stack.live`. What goes to a
simulator (`Cx::simulator`) or a game controller (`tyr_gui::gc`) is the exception: it does not depend on
what the screen shows.
`docs/divergences/gui.md` lists how it differs from the TyrSharp GUI.

No module crate depends on a simulator crate; the in-process driver in `tyr` does. The
simulator came from its own repository and is not yet written to all the rules below: it has
its own units (converted in `sim::adapter` and `sim-net` and nowhere else), its own ids and
field, and a step that allocates. `docs/sim/README.md` lists what is left to change.

## Conventions

- **Units.** Millimetres and `f32` for distance, mm/s for speed, mm/s² for acceleration.
  Angles are `base::Angle`; angular rates are `f32` rad/s. Times are `base::Timestamp` and
  `base::Duration`. Wire units are converted in `io` and nowhere else.
- **Coordinates.** The soccer AI always attacks +x. The shell mirrors on the way in and out.
- **Style.** Plain structs, enums and free functions. No `dyn`, no async, no
  `Rc<RefCell<_>>`, no inheritance-shaped trait hierarchies. A closed set is an enum and a
  `match`. Entities are indices into fixed arrays, not references. A state machine is an
  enum, a `since` timestamp and a `match`. Context is passed explicitly (`ctx: &Ctx`).
- **Messages** between modules are `Copy`, `repr(C)` structs built from `FixedVec`,
  `RobotArray` and friends, and derive `Record`. An `Option<T>` field has a layout the
  compiler chooses. That is acceptable: the host and a reloaded library come from one
  compiler, `Record::MEM` catches a change of size, and a recording stores the encoding,
  not the memory.
- **State and config** hold no `&'static str`, no function pointers, no trait objects, so
  the AI can be hot-reloaded. Module state derives `Record`, and a reload keeps it only when
  `base::schema::state_hash` is unchanged. Recordings compare `layout_hash`, which does not
  depend on memory layout or platform.
- **Snapshots.** A recording has the state of every module every two seconds, so that replay can
  start in the middle. What the shell itself remembers from tick to tick, and replay cannot take
  from the tick records, belongs in `pipeline::PerceptionMemory` or `TeamMemory`.
- **Maths functions.** Outside `base`, call `base::math::{sin, cos, atan2, ...}` or the
  `Angle` methods instead of `f32::sin` and friends, so the implementation can be switched
  for bit-identical results across platforms. `sqrt` and arithmetic are fine as they are.
- **Errors.** Module ticks return no errors. Shell code uses small plain enums that
  implement `Display`. No `anyhow`, no `thiserror`.
- **Output.** No `println!` or `eprintln!` (clippy denies them). Modules log through
  `record::log`; the `tyr` binary owns stderr. Arguments to draw, plot and log calls must be
  free of side effects: a disabled site does not evaluate them.
- **Panics.** `unwrap` is a clippy warning outside tests. Use `expect` with the reason it
  cannot fail, or handle the case. Wire data and files are never trusted.
- **Unsafe.** Denied workspace-wide. A crate that needs it (`jobs`, `testkit`, `record`, `io`,
  `tyr`, `hot`, and `tyr-gui` for its OpenGL calls) allows it on the smallest module with a
  `// SAFETY:` comment per block. `base` and every module crate forbid it.
- **Comments** say why, or what is not obvious from the code. Doc comments on public items.
  No history ("was moved from"), no restating the code.
- **Tests.** Seeded loops instead of a property-test crate; print the seed on failure.
  Compare floats with `testkit`. Soccer tests assert rules and safety, never tuned
  behaviour.

## Hot reload

With the feature `hot-reload`, which match builds never have, `tyr` goes on with a new AI between two
ticks when `cargo build -p soccer-hot` has built one. `tyr replay <recording> --watch` replays with it,
from the start or from `--from`. The AI keeps its state if `soccer::State` has the same layout, and starts afresh
otherwise. It is refused, and the stack has to be restarted, when something changed that both sides
use: the messages, `soccer::Input`, `Output` or `Role`, the entries of `soccer::Config`, the job pool or
the debug buffer. The stack keeps the configuration it has, so a new *default* is seen only after a
restart, or not at all if a file sets the value. The crate `hot` has the details.

## Dependencies

Every third-party crate is listed once in `[workspace.dependencies]`. Adding one needs: no C
in its tree, no process-global state if a module crate links it, and `cargo deny check`
passing. Not used by our code, by decision: serde, async runtimes, tracing, anyhow,
thiserror, clap, rand, rayon, nalgebra, crossbeam, notify, criterion, proptest.
`deny.toml` bans those that have ever been in the tree.

## Module crates

A module crate copies `docs/module-clippy.toml` to its own `clippy.toml` and starts with

```rust
#![forbid(unsafe_code)]
#![forbid(clippy::disallowed_macros, clippy::disallowed_methods, clippy::disallowed_types)]
```

The file bans what would break purity: clocks, threads, sockets, files, atomics and locks,
`thread_local!`, hash maps, and the maths methods of `f32`, `f64` and glam that end in a std
transcendental. `forbid` makes an `#[allow]` further down an error. The workspace only denies
the three lints, because generated code in `proto` needs `#[allow(clippy::all)]`.

The lints match paths by name, so they do not catch everything:

- Pointers in state (`&'static str`, `fn` pointers, trait objects). The type system does:
  module state must be `Record`, which has no impl for any of them.
- What a dependency does inside, a method added to std or glam after the list was written, a
  `static` of a type of our own, and values that depend on an address. Review catches these,
  and so do the golden tests, which replay a module and compare the hash of its outputs.

## Porting from TyrSharp

TyrSharp was finished in a hurry and tested in one competition. Port the intent, not the
text:

- Do not copy duplication; write the shared thing once.
- Check the maths, the physics and the SSL rules as you port. When the C# is wrong, fix it
  in Rust, add an entry to the matching file in `docs/divergences/` with the C# file and
  line, and add a test that fails with the C# behaviour.
- Deliberate design changes are in `docs/divergences/design.md`.

## Pull requests

Before asking Ali to review a pull request, have another Claude model review it first: Opus
for a simple one, Fable for a complex one.
