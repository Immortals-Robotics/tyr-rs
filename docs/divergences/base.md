# base: time, angles, containers

### Average of two angles across ±180°
- Kind: bug
- TyrSharp: `Common/Math/Angle.cs:65` at 568d84c
- What C# does: `Average(a, b)` is `a + (b - a) * 0.5` on raw radians, so the average of
  170° and -170° is 0°, the opposite direction.
- What Rust does: `Angle::midpoint` goes halfway along the shorter arc and gives 180°.
- Test: `base::angle::tests::difference_is_the_shortest_rotation`
- Parity: none. Nothing in TyrSharp calls it.

### Seconds to nanoseconds truncates
- Kind: bug
- TyrSharp: `Common/Time/Timestamp.cs:21`, `Common/Time/DeltaTime.cs:22` at 568d84c
- What C# does: `(long)(seconds * 1e9)` truncates toward zero, and for a Unix time the
  product needs 61 bits where a double has 53, so a capture time is off by up to 128 ns
  before truncation.
- What Rust does: converts whole seconds and the fraction separately and rounds.
- Test: `base::time::tests::wire_seconds_round_to_the_nearest_nanosecond`
- Parity: timestamps may differ from C# by under 1 µs.
