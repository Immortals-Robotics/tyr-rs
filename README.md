# tyr-rs

The Immortals RoboCup Small Size League stack in Rust. It replaces
[TyrSharp](https://github.com/Immortals-Robotics/TyrSharp) (C#), which is now the reference
for behaviour and no longer plays matches.

Status: the workspace and core crates are being built. No module (vision, referee, nav,
soccer) is ported yet.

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

## Layout

| Crate | Holds |
|---|---|
| `base` | time, ids, angles, geometry, fixed-capacity containers, the messages between modules, the record schema |
| `macros` | `#[derive(Config)]`, `#[derive(Record)]` |
| `config` | config trait, TOML storage (project and per-machine files), live reload, schema |
| `record` | debug draw, plot and log, per-thread buffers, the memory-mapped recording and its reader |
| `proto` | league protobuf types (generated code is committed) and the robot link protocol |
| `jobs` | a small parallel-for over a fixed worker pool |
| `io` | sockets, wire-to-internal conversion, robot link, league log reader |
| `testkit` | allocation counter, benchmark harness, float comparison |
| `tyr` | the stack binary: drivers, thread wiring, command line |
| `sim` | the simulator: a deterministic match of robots, ball and cameras, stepped in the stack's process or by `sim-cli` |
| `sim-net`, `sim-cli`, `sim-logtool` | the simulator on the network (the league's simulation protocol and grSim's), its binary `sim`, and the tool that fits it to recorded games |

The module crates (`vision`, `referee`, `nav`, `soccer`) and the GUI binary (`tyr-gui`) come
next. The design is in the architecture document linked from `CLAUDE.md`, and every
difference from TyrSharp is listed in `docs/divergences/`. The simulator has its own
documents in `docs/sim/`.
