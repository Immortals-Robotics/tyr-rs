# tyr-rs

The Immortals RoboCup Small Size League stack in Rust. It replaces
[TyrSharp](https://github.com/Immortals-Robotics/TyrSharp) (C#), which is now the reference
for behaviour and no longer plays matches.

Status: vision, referee, nav, the soccer AI, the simulator and the GUI are in and play whole
simulated games. Nothing has run on real robots yet.

## Build and test

```sh
cargo build
cargo test
cargo clippy --workspace --all-targets
cargo fmt --all
```

`rust-toolchain.toml` pins the compiler, and rustup installs it on first use. No system
packages are needed: no `protoc`, no C libraries, no CMake. Rust itself needs a linker: the
MSVC Build Tools on Windows, the Xcode command line tools on macOS, `cc` on Linux.

## Trying a change of the AI while it plays

```sh
cargo run -p tyr --features hot-reload                          # in one terminal
cargo run -p tyr --features hot-reload -- replay PATH --watch   # or on a recording, again and again
cargo build -p soccer-hot                                       # in another, after each edit
```

The stack goes on with the new AI from its next tick, and the robots do not stop. When a
change needs a restart, the stack says so and keeps the AI it has. A build without the
feature, which is what plays matches, is one static program.

A replay need not start at the beginning. This one starts at the last snapshot of the state before
63.5 s, which is up to 2 s earlier, runs the AI from there to 66 s, and writes the result to a session
of its own:

```sh
cargo run -p tyr -- replay PATH --from 63.5 --to 66 --record DIR
```

"Replay from here" in the GUI does this from the moment that is on the screen, and shows the original
and the result in turn. It takes the recorded configuration, or the file as it is now. It runs the
`tyr` beside it, so build that after each change.

## The GUI

```sh
cargo run -p tyr-gui                # lists the sessions in ./sessions, and finds a running stack
cargo run -p tyr-gui -- PATH        # a session, or a directory of sessions
cargo run -p tyr-gui -- --port N    # the control port of the stack, when it is not 5680
cargo run -p tyr-gui -- --demo      # a made-up session that keeps growing, and a made-up stack
```

It shows what a stack recorded, while it runs or afterwards: field, timeline, plots, logs,
configuration, robots and messages, all at one time cursor. When a stack runs on the same
machine it connects to it, opens the session it records, and offers the controls: the
emergency stop (also Esc, and Start on a gamepad) and re-arm, each team's AI switch, robots
taken by hand or driven on the bench with keys or a gamepad, config edits that are saved only
on request, and debug call sites switched on and off. Its Simulator pane starts our simulator for the
stack to play in, pauses and slows it, and puts the ball and the robots where the field is clicked. Its
Game controller pane downloads and starts the league's game controller, referees a match with it and
asks it for what a team may ask for. It is a separate program: when it is
closed or crashes, the robots it held halt, until another window takes them over or gives them
back to the AI, and the rest play on. It needs OpenGL 3.3 or OpenGL ES 3.0.
On Linux the window libraries are loaded at run time, as on any desktop: Wayland, or X11
with `libxkbcommon-x11`.

## Layout

| Crate | Holds |
|---|---|
| `base` | time, ids, angles, geometry, fixed-capacity containers, the messages between modules, the record schema |
| `macros` | `#[derive(Config)]`, `#[derive(Record)]` |
| `config` | config trait, TOML storage (project and per-machine files), live reload, schema |
| `record` | debug draw, plot and log, per-thread buffers, the memory-mapped recording and its reader |
| `proto` | league protobuf types (generated code is committed) and the robot link protocol |
| `jobs` | a small parallel-for over a fixed worker pool |
| `guard` | turns a panic in a tick into a value |
| `vision`, `referee`, `nav`, `soccer` | the modules: plain data and one step function each |
| `hot`, `soccer-hot` | the AI as a library that a running stack can load again, for dev builds |
| `io` | sockets, wire-to-internal conversion, robot link, league log reader |
| `playbook` | the plays for our free kicks: what one is, what is wrong with it, when everything in it happens |
| `testkit` | allocation counter, benchmark harness, float comparison |
| `tyr` | the stack binary: drivers, thread wiring, command line |
| `sim` | the simulator: a deterministic match of robots, ball and cameras, stepped in the stack's process or by `sim-cli` |
| `sim-net`, `sim-cli`, `sim-logtool` | the simulator on the network (the league's simulation protocol and grSim's), its binary `sim`, and the tool that fits it to recorded games |
| `tyr-gui` | the GUI: a separate program that reads a recording, live or finished, controls a running stack, and edits the plays for free kicks |

The design is in the architecture document linked from `CLAUDE.md`, and every difference from TyrSharp is listed
in `docs/divergences/`. The simulator has its own documents in `docs/sim/`.
