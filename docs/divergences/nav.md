# nav

Trajectories, the obstacle map, the obstacles a robot sees and the path planner. TyrSharp
paths are at commit 568d84c.

`crates/nav/tests/parity.rs` compares the three parts with reference data from TyrSharp's own
code. Trajectories and map queries are the same to the last bit. Plans are the same but for
the first entry below; with that one bug put back, all of them are.

## Bugs

### A trajectory ends when its first axis arrives
- Kind: bug
- TyrSharp: `Soccer/Navigation/Trajectory/Trajectory2D.cs:26` at 568d84c
- What C# does: `EndTime` is the smaller of the end times of the two axes. Where the axes
  cannot be made to arrive together, the trajectory counts as over while one axis still
  moves: its duration is too short in the planner's penalty and the obstacle check stops
  early. The plain case is a move straight along x or y from rest. Its duration is 0, so
  the planner sees no path to check and `CurrentMotion`
  (`Soccer/Robot/Robot.Navigation.cs:25-28`) commands no velocity at all.
- What Rust does: a trajectory lasts until the last axis has arrived.
- Test: `nav::traj::tests::straight_along_an_axis_lasts_as_long_as_the_moving_axis`
- Parity: the cost of a detour changes wherever a robot has to brake on one axis longer
  than it moves on the other, so some plans pick another detour: 30 of the 800 reference
  plans. With `Traj2::duration` taking the smaller time, all 800 match.

### A stop from rest is at the field centre
- Kind: bug
- TyrSharp: `Soccer/Navigation/Trajectory/Trajectory2DFullStop.cs:40-44` and
  `Soccer/Navigation/Trajectory/Trajectory1DPieced.cs:25` at 568d84c
- What C# does: a full stop of a robot that does not move is the empty trajectory, whose
  position is 0 on both axes at all times. Whatever reads where that trajectory is, the
  drawing for one, gets the field centre.
- What Rust does: `Traj2::rest(p)` stays at the robot.
- Test: `nav::traj::tests::full_stop_brakes_along_the_velocity`
- Parity: none, the velocity is zero in both.

### A robot about to hit something does not brake
- Kind: bug
- TyrSharp: `Soccer/Robot/Robot.Navigation.cs:131-135` at 568d84c (audit U2)
- What C# does: works out whether the trajectory hits a physical obstacle within three
  times the braking time, and then does nothing with the answer: the full stop is
  commented out. C++ Tyr brakes.
- What Rust does: brakes at `brake.accel` (8000 mm/s², twice the normal profile, as the C#
  intends) when the robot is faster than `brake.above_speed` and its trajectory hits a
  robot, the ball or a goal wall within the lookahead. `brake.enabled` switches it off, and
  so does `no_brake` on a request. At or below the threshold nothing is checked; C# would
  check a lookahead of zero there, which is hit only by a robot already inside an obstacle.
- Test: `nav::tick::a_robot_about_to_hit_another_brakes_hard` (`tests/tick.rs`)
- Parity: the commanded velocity whenever the brake engages.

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
- Test: `nav::tick::slow_game_states_only_lower_the_speed` (`tests/tick.rs`)
- Parity: moves with a profile below 900 mm/s during stop and timeouts.

## Design

### One tick function, state in the caller
- Kind: design
- TyrSharp: `Soccer/Robot/Robot.Navigation.cs`, `Soccer/Robot/NavigationFlags.cs`,
  `Soccer/Navigation/Planner/Planner.cs:17-21` at 568d84c
- What C# does: each `Robot` owns a map, a planner with its own `Random` and the last
  trajectory, and starts a task per `Navigate` call. Eleven flags say what to avoid; five
  of them and two fields on the robot are about the distance to the ball.
- What Rust does: `nav::tick` takes a `Request` per robot and gives a `Motion` per robot.
  What is remembered (the last commanded velocity, the last waypoint, the last free point
  and a random stream per robot) is in `nav::State`. The ball flags and radii are one enum,
  `BallKeepOut`. Robots are planned as jobs, and the result does not depend on the number
  of threads.
- Test: `nav::tick::threads_do_not_change_the_result`, `nav::tick::a_tick_does_not_allocate`
- Parity: none for a single plan. The random numbers are another sequence, so a game is
  compared in its statistics.

### The commanded velocity is one real tick ahead
- Kind: design
- TyrSharp: `Soccer/Robot/Robot.Navigation.cs:25-28` at 568d84c
- What C# does: commands the velocity of the trajectory at the smoothed tick time.
- What Rust does: at the `dt` of the tick input, at most `max_tick` (30 ms), so a stalled
  tick is not followed by a jump in speed. Time is data in every module.
- Parity: the same at a steady tick rate.

### Detours are dropped as soon as they cannot win
- Kind: design
- TyrSharp: `Soccer/Navigation/Planner/Planner.cs:49-88` at 568d84c
- What C# does: works out every one of the 48 detours and the remembered one in full, each
  with up to 15 trajectories and path checks. This is where its 30 ms ticks came from.
- What Rust does: evaluates the remembered detour first and keeps a lower bound of the
  penalty of each other one, which is dropped once it can no longer be chosen. All random
  numbers are drawn before, in TyrSharp's order. The answer is the same to the last bit.
- Test: `nav::planner::tests::agrees_with_the_full_search`
- Parity: none.

### The map has boxes instead of a grid
- Kind: design
- TyrSharp: `Soccer/Navigation/Obstacle/Map.cs:13` and `:22-32` at 568d84c
- What C# does: sorts the obstacles into a grid of 400 mm cells, and after each piece of a
  path that hits nothing also asks whether its end is inside an obstacle.
- What Rust does: keeps a box around each of at most 64 obstacles and one around the path,
  and tests only the obstacles whose boxes meet. The second question is never asked: a
  piece that ends inside an obstacle hits it.
- Test: `nav::map::tests::paths_get_the_plain_answer`,
  `nav::map::tests::points_and_segments_get_the_plain_answer`
- Parity: none.

### One lookahead
- Kind: design
- TyrSharp: `Soccer/Navigation/Planner/Planner.cs:41` and
  `Soccer/Navigation/Planner/Planner.ChainSearch.cs:39` at 568d84c
- What C# does: checks the direct path and the second leg of a detour for the default 3 s
  of `HasCollision`, and the whole detour for the configured `LookaheadTime`.
- What Rust does: `planner.lookahead` everywhere.
- Parity: none while the config is 3 s, which it is.

### A target that is not a number stops the robot
- Kind: design
- TyrSharp: `Soccer/Robot/Robot.Navigation.cs:89` at 568d84c
- What C# does: plans to it, and commands whatever comes out.
- What Rust does: brakes with the acceleration of the request and logs a warning. No
  velocity that is not a number leaves `nav::tick` or is kept for the next tick.
- Test: `nav::tick::a_target_that_is_not_a_number_stops_the_robot`
- Parity: none.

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

## Checked and kept

Things that look odd in TyrSharp and are the same here, so that nobody reports them twice.

- A robot that starts inside a closed area ignores all closed areas until it is out, also
  another one on its way (`Planner.cs:28-32`).
- Detour points are not kept inside the field. The waypoint is, afterwards
  (`Robot.Navigation.cs:110-115`), so near a wall the robot can drive a path that was not
  the one checked.
- The turn-off to the target is accepted on a check of the second leg alone, and the
  penalty checks the whole detour with other sample points. Where a path grazes a robot
  the two can disagree, the remembered detour then looks bad for a tick, and the robot can
  switch sides. Seen about once in 7000 plans in front of a wall of robots.
- The search for a free point tries 1000 random points on every tick on which the target
  or the start is blocked, because the rings before it are too coarse to end it
  (`Planner.NearestFree.cs:30-48`). Rust checks the distance before the map, which makes
  them cheap.
- With a start above the speed limit, the distance that decides between a triangle and a
  trapezoid speed profile is too short by v²/a (`TrajectoryBangBang.cs`, as in the TIGERs
  original). The choice comes out right all the same:
  `nav::traj::tests::faster_than_allowed`.
- The keep-out around the placement line is 1100 mm, twice what the rules ask.
