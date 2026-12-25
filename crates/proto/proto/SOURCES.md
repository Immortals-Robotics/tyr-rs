# Where the protocol files come from

Unmodified copies, fetched on 2026-12-25 from `raw.githubusercontent.com` at the commits below.
After changing one, run `BLESS=1 cargo test -p proto --test drift`. If `src/gen/` does not compile
(a merge conflict, for example), restore it from git first. If a required field changed, update the
shapes in `src/check.rs` too; `cargo test -p proto` names the message.

| Directory | Repository | Path there | Commit (date) | Licence of the repository |
|---|---|---|---|---|
| `ssl-game-controller/` | [RoboCup-SSL/ssl-game-controller](https://github.com/RoboCup-SSL/ssl-game-controller) | `proto/` | `d267f6b7146a77c8ee1e8b89c700a3c5371b3bad` (2026-12-21) | GPL-3.0 (`LICENSE`) |
| `ssl-simulation-protocol/` | [RoboCup-SSL/ssl-simulation-protocol](https://github.com/RoboCup-SSL/ssl-simulation-protocol) | `proto/` | `65ad6148671a2b1ead58be0b625ca0f8d269ced8` (2026-07-08) | GPL-3.0 (`LICENSE`) |
| `grSim/` | [RoboCup-SSL/grSim](https://github.com/RoboCup-SSL/grSim) | `src/proto/` | `fe2bd2915a46f9f11ea6cb48dc426b8047952073` (2026-03-31) | GPL-3.0 or later (`LICENSE.md`) |

None of the files has a licence header of its own. The comments in the generated code in `src/gen/`
are copied from them.

## Left out

- `ssl-simulation-protocol`: its copies of `ssl_vision_detection.proto`, `ssl_vision_geometry.proto`
  and `ssl_gc_common.proto`. They are older versions of the game controller's files with the same
  field numbers, but without detection field 8 and geometry fields 10 to 17. The simulation files
  are compiled against the game controller's, so there is one `GeometryData`, not two.
- `ssl-simulation-protocol/proto/erforce/`: ER-Force's own settings, carried in an `Any` field.
  Nothing here reads or sends them.
- `ssl-game-controller`: `api`, `ci`, `engine`, `rcon`, `statemachine` and `state/ssl_gc_state.proto`.
  They are for controlling the game controller, not for playing. The remote control client in
  TyrSharp's `Control` project uses messages from `rcon`; add `rcon/ssl_gc_rcon.proto` and
  `rcon/ssl_gc_rcon_remotecontrol.proto` when it is ported.
- `grSim`: its copies of the league files.
