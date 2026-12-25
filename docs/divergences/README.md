# Differences from TyrSharp

The port keeps TyrSharp's intended behaviour and fixes what is wrong. Every place where the
Rust code does not do what the C# does is listed here, one file per area, so that a parity
comparison can mask it and a reader can tell a fix from a regression.

There are two kinds of entry:

- **Design**: a deliberate change agreed in the architecture (for example the AI always
  attacking +x).
- **Bug**: a defect found in TyrSharp while porting. It is fixed in Rust and left alone in
  TyrSharp, which no longer plays matches.

## Format

```markdown
### <short name>
- Kind: bug | design
- TyrSharp: `<path>:<line>` at commit <sha>
- What C# does: ...
- What Rust does: ...
- Test: `<crate>::<test path>`
- Parity: what a comparison with C# has to mask, or "none"
```

A bug entry needs a test that fails with the C# behaviour. When Rust and C# disagree and it
is not clear which is right, check the maths, the SSL rules and C++ Tyr before writing it
down as a bug.

## Files

- [design.md](design.md): the deliberate changes from the architecture
- [base.md](base.md): time, angles, containers
- [base-geom.md](base-geom.md): geometry
- [base-numeric.md](base-numeric.md): filters, fits, random numbers
- [base-msg.md](base-msg.md): messages between modules, field geometry
- [base-ball.md](base-ball.md): ball trajectory model
- [config.md](config.md): configuration
- [record.md](record.md): debug data and recording
- [io.md](io.md): protocols, sockets, wire conversion
- [shell.md](shell.md): stopping, command ownership, tick timing
- [vision.md](vision.md): cameras and their clocks, trackers, kick detection and estimators
- [nav.md](nav.md): trajectories, obstacles, path planning
- [soccer.md](soccer.md): the AI: plays, roles, knowledge, tactics, skills
- [gui.md](gui.md): the viewer and the controls of a running stack

Module ports add `referee.md`.
