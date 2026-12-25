# Deliberate changes

These come from the agreed architecture. Each is a known difference that a comparison with
TyrSharp leaves out.

### Side normalisation
- Kind: design
- What C# does: plays in world coordinates; code multiplies by a side sign.
- What Rust does: the AI always attacks +x. The world is mirrored once on the way in and
  commands, targets and debug draws are mirrored back on the way out.
- Parity: soccer is compared at scenario level only.

### Tactic lifetime by identity
- Kind: design
- What C# does: a tactic is rebuilt when its role record compares unequal, which for
  Supporter and Mark is every tick.
- What Rust does: tactic state persists while the robot keeps the same role kind and
  identity (opponent id for Mark, slot for Defender, zone for Supporter).

### Persistent skill state
- Kind: design
- What C# does: skill objects are rebuilt and can lose state between ticks (audit NS2).
- What Rust does: skill state lives in `soccer::State`.

### Kick and chip in physical units
- Kind: design
- What C# does: `Command.Shoot` and `Command.Chip` have no unit; each sender scales them.
- What Rust does: a kick is a ball exit speed in mm/s and a chip is a distance in mm.
  Calibration to device units happens in `io`.

### Hysteresis as durations
- Kind: design
- What C# does: some hysteresis counts ticks (`Referee.cs`, `Defender.cs`).
- What Rust does: every hysteresis is a `Duration`.

### Angles wrap, rates are plain numbers
- Kind: design
- TyrSharp: `Common/Math/Angle.cs` at 568d84c
- What C# does: `Angle` stores any radian value and is also used for angular velocity.
  `<` and `>` compare raw differences; equality has a 0.001 rad tolerance.
- What Rust does: `Angle` is always within [-π, π), has no ordering and compares exactly.
  An angular rate is an `f32` in rad/s.

### One monotonic clock
- Kind: design
- What C# does: `Timestamp.Now` reads the wall clock (`DateTime.UtcNow`) anywhere.
- What Rust does: only the shell reads a clock; it is monotonic and anchored to Unix time
  at start. Modules see time only in their input.
