# base: ball model

TyrSharp paths are at commit 568d84c. The two-phase flat model and the fixed-loss chip model
are the same as in TyrSharp, and so is gravity (9810 mm/s²).

## Bugs

### A kick that barely lifts the ball rolls at once
- Kind: bug
- TyrSharp: `Vision/Trajectory/BallChip.cs:128` at 568d84c
- What C# does: a ball with any upward speed uses the chip model. If the hop is lower than
  `MinHopHeight` the ball starts rolling at its full kick speed: it skips the slide and gets
  its spin from nowhere. Kicked at 6 m/s with 0.4 m/s upwards it runs 69 m. The same kick
  without the 0.4 m/s runs 34 m.
- What Rust does: a ball that does not hop is a ball on the ground, and slides first if it has
  no spin.
- Test: `base::ball::tests::a_kick_that_barely_lifts_the_ball_slides`
- Parity: chip fits with an upward speed under 443 mm/s.

### A ball just above the ground jumps
- Kind: bug
- TyrSharp: `Vision/Trajectory/BallChip.cs:130` at 568d84c
- What C# does: a state in a hop lower than `MinHopHeight` is taken back to where that hop
  would have started, and rolls from there. The state at time 0 is not the state it was given:
  at 8 mm and 2 m/s the ball has already lost 10 mm/s.
- What Rust does: it rolls from where it is.
- Test: `base::ball::tests::a_ball_just_above_the_ground_does_not_jump`
- Parity: balls below 10 mm that do not come from a higher hop.

### Touchdown of a ball that does not hop
- Kind: bug
- TyrSharp: `Vision/Trajectory/BallChip.cs:58` at 568d84c
- What C# does: `GetNextTouchdown` ignores `MinHopHeight`, so interception waits for the
  touchdown of a ball that `GetState` has rolling on the ground.
- What Rust does: `next_touchdown` is `None` when `predict` keeps the ball on the ground.
- Test: `base::ball::tests::a_kick_that_barely_lifts_the_ball_slides`
- Parity: as for the first entry.

### The closest rolling point can be under a flying ball
- Kind: bug
- TyrSharp: `Vision/Trajectory/BallChip.cs:153` at 568d84c
- What C# does: `ClosestRollingPoint` of a chip searches from where the ball is now, so a
  receiver can be sent under the top of the arc.
- What Rust does: `closest_point_on_path` takes the height a robot can reach and leaves out
  everything before the last touchdown of a higher hop.
- Test: `base::ball::tests::closest_point_is_not_under_a_high_ball`
- Parity: receive points for chipped balls.

### A slip of 0.01 to 0.03 mm/s breaks the flat model
- Kind: bug
- TyrSharp: `Vision/Trajectory/BallFlat.cs:28` with `Common/Extensions/Vector2Extensions.cs:44`
  at 568d84c
- What C# does: the ball counts as sliding from a slip of 0.01 mm/s, but `WithLength` returns
  zero for vectors shorter than 0.032 mm/s. The switch time is then a division by zero, and the
  ball never slows down or lands astronomically far away. It takes a state predicted to within
  a few microseconds of the switch, so it is very rare.
- What Rust does: needs no threshold. The slide of a tiny slip is just short.
- Test: `base::ball::tests::a_ball_with_the_slightest_slip_still_stops`
- Parity: none in practice

### Endless loop when a bounce loses no height
- Kind: bug
- TyrSharp: `Vision/Trajectory/BallChip.cs:176` at 568d84c
- What C# does: with `ChipDampingZ` at 1 or more, which config and the vision geometry packet
  can both set, the loop in `RestTime` never ends.
- What Rust does: ends the hops after 64.
- Test: `base::ball::tests::bad_numbers_neither_hang_nor_panic`
- Parity: none

### A ball at rest keeps a rounding error of speed
- Kind: bug
- TyrSharp: `Vision/Trajectory/BallFlat.cs:102`, `Vision/Trajectory/BallChip.cs:139` at 568d84c
- What C# does: the final velocity is `v + a * (v / a)`, which can leave around 0.0002 mm/s in
  either direction, so a stopped ball can have a heading, even backwards.
- What Rust does: exactly zero velocity and spin.
- Test: `base::ball::tests::stops_and_stays`
- Parity: compare with a tolerance.

### Arrival times assume a constant ball speed
- Kind: bug
- TyrSharp: `Soccer/Knowledge/Knowledge.Defense.cs:45`, `Soccer/Skills/InterceptV2.cs:237` at
  568d84c
- What C# does: divides the distance by the current speed. A 6 m/s kick is expected after 6 m
  in 1 s and takes 1.35 s. A ball that stops on the way is expected too.
- What Rust does: `closest_point_on_path` also returns when the ball is there, from the model.
  A ball that stops on the way has its closest point where it stops. Its use comes with the
  port of `soccer`.
- Test: `base::ball::tests::time_to_a_point_counts_the_deceleration`
- Parity: goalkeeper dive and imminent impact decisions.

## Design

### One function per question
- Kind: design
- TyrSharp: `Common/Vision/IBallTrajectoryFactory.cs:7`, `Common/Vision/Data/IBallTrajectory.cs:9`
- What C# does: a factory behind a service locator makes a trajectory object for each query.
  `FromKickedBall` differs from `FromState` only in choosing the model by the upward speed.
- What Rust does: `predict` and its siblings are functions of a `BallState` and a `BallModel`. A
  kick is a state without spin.
- Parity: none
