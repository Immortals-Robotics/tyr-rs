# nav: obstacles

TyrSharp paths are at commit 568d84c.

## Bugs

### Teammates grow with our own speed
- Kind: bug
- TyrSharp: `Soccer/Robot/Robot.Obstacles.cs:60` at 568d84c (audit S4)
- What C# does: every teammate gets `CalculateRobotRadius(State)`, where `State` is the robot
  being planned. The map's margin already has that growth, so our speed counts twice and the
  teammate's motion never. `NoExtraMargin` does not switch it off, as it does for opponents.
  C++ Tyr has the same code.
- What Rust does: a teammate gets the same radius as an opponent, from the closing speed,
  and `exact_margins` holds for both.
- Test: `nav::obstacles::tests::a_teammate_grows_with_the_closing_speed_and_not_with_ours`,
  `nav::obstacles::tests::exact_margins_hold_for_teammates_and_opponents`
- Parity: teammate circles whenever the planned robot is faster than 1000 mm/s or the two
  approach faster than 300 mm/s.

### Robots grow when they separate instead of when they approach
- Kind: bug
- TyrSharp: `Soccer/Robot/Robot.Obstacles.cs:26-30` at 568d84c
- What C# does: the extension grows with `(other.v - self.v) · unit(other.p - self.p)`, which
  is the rate at which the distance between the two increases. An opponent coming straight at
  us has its bare radius, and one driving away has up to 150 mm more. C++ Tyr has the same
  sign.
- What Rust does: uses the closing speed, the negative of that. The extension starts at
  300 mm/s and reaches its 150 mm at 1800 mm/s, as before.
- Test: `nav::obstacles::tests::robots_grow_when_they_approach_and_not_when_they_separate`
- Parity: the radius of every opponent that moves relative to us faster than 300 mm/s.

### A robot at our own position is no obstacle
- Kind: bug
- TyrSharp: `Soccer/Robot/Robot.Obstacles.cs:27` at 568d84c
- What C# does: normalises the zero vector between the two positions. The radius becomes NaN,
  and a circle with a NaN radius contains nothing.
- What Rust does: without a direction there is no closing speed, so the robot keeps its bare
  radius.
- Test: `nav::obstacles::tests::robots_at_the_same_place_still_block`
- Parity: only when two tracked positions are identical.

### The goal walls at +y stand inside the goal
- Kind: bug
- TyrSharp: `Soccer/Robot/Robot.Obstacles.cs:107-109`, `:113`, `:128-131` and `:136-139` at
  568d84c
- What C# does: `goal_width` is measured between the inner edges of the posts. The 20 mm wall
  at -y is outside that, at `[-w/2 - 20, -w/2]`, but the one at +y is at `[w/2 - 20, w/2]`,
  inside the mouth. Its extension behind the goal is shifted the same way. C++ Tyr has the
  same goal walls.
- What Rust does: `[w/2, w/2 + 20]` at +y, the mirror image of -y.
- Test: `nav::obstacles::tests::goal_walls_are_outside_the_mouth`,
  `nav::obstacles::tests::goal_walls_are_mirror_images`
- Parity: the walls at +y are 20 mm further out.

### Slow game states speed slow robots up
- Kind: bug
- TyrSharp: `Soccer/Robot/Robot.Navigation.cs:93-98` at 568d84c
- What C# does: during stop and timeouts it sets the speed of the profile to `SlowdownSpeed`,
  900 mm/s, also when the skill asked for less. C++ Tyr takes the smaller of the two.
- What Rust does: takes the smaller of the two.
- Test: `nav::tests::slow_game_states_only_lower_the_speed`
- Parity: moves with a profile below 900 mm/s during stop and timeouts.

## Design

### The ball can be reached without a referee
- Kind: design
- TyrSharp: `Soccer/RefereeStateExtensions.cs:37` at 568d84c
- What C# does: `AllowedNearBall` is false in the `None` state, before any referee packet.
- What Rust does: `GameState::Unknown` allows it. Only manual control moves robots then, in a
  lab, and it has to reach the ball.
- Test: `nav::obstacles::tests::without_a_referee_the_ball_can_be_reached`
- Parity: the ball keep-out before the first referee packet.

### The placement line is one shape
- Kind: design
- TyrSharp: `Soccer/Robot/Robot.Obstacles.cs:199-211` at 568d84c
- What C# does: puts circles of twice `BallAreaRadius`, 1100 mm, at most 550 mm apart from the
  ball towards the target, with none at the target. The sides are scalloped, the end reaches
  less far past the target, and with the ball on the target there is no circle at all.
- What Rust does: one capsule from the ball to the target, which is the shape in the rules.
  Its radius is `placement_keep_out`, 1100 mm by default.
- Test: `nav::obstacles::tests::the_placement_line_is_equally_wide_everywhere`
- Parity: the closed area is a little larger, most of all past the target.
- Open question: the rules ask for 500 mm from the line. With a capsule the doubled radius is
  no longer needed to cover the target, so it is up for tuning.

### Obstacles at their true size, areas by side
- Kind: design
- TyrSharp: `Soccer/Robot/Robot.Obstacles.cs:53` and `:160-196` at 568d84c
- What C# does: places our and the opponent's areas with `Context.SideSign`. Each side wall of
  a goal is two rectangles, the wall and its extension.
- What Rust does: takes the areas from `FieldGeometry`, with our goal at -x. Each side wall is
  one rectangle that covers both. As in C#, obstacles go into the map at their true size and
  the map grows them by the margin of the planned robot.
- Parity: compare maps after side normalisation, and side walls as a union.
