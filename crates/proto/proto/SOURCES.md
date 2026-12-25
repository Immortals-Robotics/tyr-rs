# Where the protocol files come from

Unmodified copies. The first two rows were fetched on 2026-12-25 from `raw.githubusercontent.com`
at the commits below; the last two are second-hand, see "Through the Simulator repository".
After changing one, run `BLESS=1 cargo test -p proto --test drift`. If `src/gen/` does not compile
(a merge conflict, for example), restore it from git first. If a required field changed, update the
shapes in `src/check.rs` too; `cargo test -p proto` names the message.

| Directory | Repository | Path there | Commit (date) | Licence of the repository |
|---|---|---|---|---|
| `ssl-game-controller/` | [RoboCup-SSL/ssl-game-controller](https://github.com/RoboCup-SSL/ssl-game-controller) | `proto/` | `d267f6b7146a77c8ee1e8b89c700a3c5371b3bad` (2026-12-21) | GPL-3.0 (`LICENSE`) |
| `ssl-simulation-protocol/` | [RoboCup-SSL/ssl-simulation-protocol](https://github.com/RoboCup-SSL/ssl-simulation-protocol) | `proto/` | `65ad6148671a2b1ead58be0b625ca0f8d269ced8` (2026-07-08) | GPL-3.0 (`LICENSE`) |
| `ssl-simulation-protocol/erforce/` | the same, through [Immortals-Robotics/Simulator](https://github.com/Immortals-Robotics/Simulator) | `proto/erforce/`; `protocol/erforce/` in Simulator | Simulator `c70fd8d` | GPL-3.0 (`LICENSE`) |
| `grsim/` | [RoboCup-SSL/grSim](https://github.com/RoboCup-SSL/grSim), through Immortals-Robotics/Simulator | `src/proto/`; `protocol/grsim/` in Simulator | Simulator `c70fd8d` | GPL-3.0 (`LICENSE.md`) |

None of the files has a licence header of its own. The comments in the generated code in `src/gen/`
are copied from them.

## Through the Simulator repository

Simulator vendored these files from the upstream repositories and did not record the upstream
commits. Compared with upstream on 2026-12-25:

- `grsim/`: the same as grSim's `master`.
- `erforce/ssl_simulation_custom_erforce_robot_spec.proto`: the same as at `65ad614`.
- `erforce/ssl_simulation_custom_erforce_realism.proto`: has two fields more than at `65ad614` and on
  `master`, `object_position_offset` (16) and `missing_robot_detections` (17). Where they come from
  is not known. The simulator reads both, so do not replace the file with the upstream one.

## Left out

- `ssl-simulation-protocol`: its copies of `ssl_vision_detection.proto`, `ssl_vision_geometry.proto`
  and `ssl_gc_common.proto`. They are older versions of the game controller's files with the same
  field numbers, but without detection field 8 and geometry fields 10 to 17. The simulation files
  are compiled against the game controller's, so there is one `GeometryData`, not two.
- ssl-vision's own copies of the tracked-frame messages. The game controller's have the same wire
  format.
- `ssl-game-controller`: `api`, `ci`, `engine`, `rcon`, `statemachine` and `state/ssl_gc_state.proto`.
  They are for controlling the game controller, not for playing. The remote control client in
  TyrSharp's `Control` project uses messages from `rcon`; add `rcon/ssl_gc_rcon.proto` and
  `rcon/ssl_gc_rcon_remotecontrol.proto` when it is ported.
