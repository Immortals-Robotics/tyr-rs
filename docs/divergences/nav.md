# nav

Trajectories, the obstacle map, the obstacles a robot sees and the path planner. TyrSharp
paths are at commit 568d84c.

`crates/nav/tests/parity.rs` compares the three parts with reference data from TyrSharp's own
code. On x86-64 Linux, where the data was made, it asserts that trajectories and the
yes-or-no answers of the map are the same to the last bit, that collision times along a path
are within 0.1 ms (one of 4800 is not the same number), and that plans are within 0.01 mm
(about half have a point that is a few last bits off) but for the 30 that the first entry
below changes. With that one bug put back, all of them are. What we plan for those 30 is
written down in the test, so a change to them is noticed.

## Bugs

### A trajectory ends when its first axis arrives
- Kind: bug
- TyrSharp: `Soccer/Navigation/Trajectory/Trajectory2D.cs:26` at 568d84c
- What C# does: `EndTime` is the smaller of the end times of the two axes. Where the axes
  cannot be made to arrive together, the trajectory counts as over while one axis still
  moves: its duration is too short in the planner's penalty and the obstacle check stops
  early. The plain case is a move straight along x or y from rest. Its duration is 0, so
  the planner sees no path to check and `CurrentMotion`
  (`Soccer/Robot/Robot.Navigation.cs:25-28`) commands no velocity at all. C++ Tyr takes the
  same minimum (`source/soccer/navigation/trajectory/trajectory_2d.h:70`).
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
  300 mm/s and reaches its 150 mm at 1800 mm/s, as before. The 150 mm are
  `obstacles.closing_growth`; zero keeps every robot at its true size.
- Test: `nav::obstacles::tests::robots_grow_when_they_approach_and_not_when_they_separate`
- Parity: the radius of every opponent that moves relative to us faster than 300 mm/s.
- Risk: the growth now does what it was meant to, which never ran in a match in either
  codebase. A robot coming at ours at 1.8 m/s is 240 mm in radius instead of 90, so ours
  counts as inside it from 330 mm between the centres and starts to back out. The numbers
  were never tuned with the right sign. Try it in the simulator before a match.

### A robot at our own position is no obstacle
- Kind: bug
- TyrSharp: `Soccer/Robot/Robot.Obstacles.cs:27` at 568d84c
- What C# does: normalises the zero vector between the two positions. The radius becomes NaN,
  and a circle with a NaN radius contains nothing.
- What Rust does: without a direction there is no closing speed, so the robot keeps its bare
  radius.
- Test: `nav::obstacles::tests::robots_at_the_same_place_still_block`
- Parity: only when two tracked positions are identical.

### The goal walls at +y and at the back stand inside the goal
- Kind: bug
- TyrSharp: `Soccer/Robot/Robot.Obstacles.cs:107-109`, `:113`, `:128-131` and `:136-139`
  for the side walls, `:146-155` for the back walls, at 568d84c
- What C# does: `goal_width` is measured between the inner edges of the posts. The 20 mm wall
  at -y is outside that, at `[-w/2 - 20, -w/2]`, but the one at +y is at `[w/2 - 20, w/2]`,
  inside the mouth. Its extension behind the goal is shifted the same way. C++ Tyr has the
  same side walls (`source/soccer/robot/set_obstacles.cpp:110-156`) and neither extensions
  nor back walls.
  The back wall is the last 20 mm of the goal's depth, which is also measured on the
  inside.
- What Rust does: `[w/2, w/2 + 20]` at +y, the mirror image of -y, and the back wall behind
  the depth.
- Test: `nav::obstacles::tests::goal_walls_are_outside_the_mouth`,
  `nav::obstacles::tests::goal_walls_are_mirror_images`
- Parity: the walls at +y and the back walls are 20 mm further out.

### Robots touched the ball on their way out of its keep-out
- Kind: bug
- TyrSharp: `Soccer/Robot/Robot.Obstacles.cs:85-93`, `Soccer/Navigation/Planner/Planner.cs` at 568d84c
- What C# does: a robot that starts inside a keep-out plans its way out by the physical
  obstacles alone, and the ball is one at its true size. The way may graze it, and a robot is
  not that exact. When the teams change ends before a kickoff, robots that crossed the middle
  touched the ball in 17 of 200 simulated kickoffs.
- What Rust does: the physical obstacle is 60 mm larger than the ball, or as large as the
  keep-out the robot asked for if that is less. The same 200 kickoffs have one touch.
- Test: `nav::obstacles::tests::the_ball_is_kept_as_far_as_the_rules_and_the_order_say`,
  and with `TYR_SEEDS=100` `tyr/tests/rules.rs::nobody_touches_the_ball_before_the_kickoff`
- Parity: only for a robot within the keep-out of a ball it may not touch.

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

### Braking before a collision is on
- Kind: design
- TyrSharp: `Soccer/Robot/Robot.Navigation.cs:119-136` at 568d84c (audit U2)
- What C# does: works out whether the trajectory hits a physical obstacle within three
  times the braking time, and does nothing with the answer. The full stop was commented
  out on purpose in commit 2d78c4e, "Remove collisionImminent (Should be changed)". C++
  Tyr brakes.
- What Rust does: has the brake, behind `brake.enabled`, which is on by default. A robot
  faster than `brake.above_speed` whose trajectory hits a robot, the ball or a goal wall
  within the lookahead brakes at `brake.accel` (8000 mm/s², twice the normal profile, as the
  C# intends). `no_brake` on a request switches it off for that robot. At or below the
  threshold nothing is checked; C# would check a lookahead of zero there, which is hit only by
  a robot already inside an obstacle.
- Test: `nav::tick::a_robot_about_to_hit_another_brakes_hard`,
  `nav::tick::the_brake_takes_the_speed_out_of_a_crash` (`tests/tick.rs`)
- Parity: robots brake where they crashed.
- Why it is on: in the simulator, over 100 games of 30 s of open play with six against six,
  the robots of both teams ran into each other above 1.5 m/s (the speed the rules call a
  crash, along the line between the two) 166 times without the brake and 28 times with it,
  and above 2.5 m/s 33 times and 3 times. The play did not suffer: 835 kicks and 15 goals
  without, 864 and 23 with. In the second test a robot at full speed meets another that
  turns up 900 mm ahead: without the brake it hits at 3.2 m/s, with it at 0.3 m/s.
- Not proven: that a real robot brakes at `brake.accel` without slipping. What made the team
  switch it off is not written down anywhere.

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

### A robot that is not moved starts from rest and forgets its detour
- Kind: design
- TyrSharp: `Soccer/Robot/Robot.Navigation.cs:23-28`, `Soccer/Robot/Robot.cs:104`,
  `Soccer/Ai.cs:215` and `Soccer/Navigation/Planner/Planner.cs:20` at 568d84c
- What C# does: the planner keeps its last detour point until the next `Navigate`, however
  much later that is and whatever its target then is, and the old point gets the bonus that
  keeps a robot on its side of an obstacle. A robot without a skill is halted, which empties
  its trajectory, so it starts from rest as in Rust. A robot that is not seen, or whose
  skill does not navigate, keeps its last trajectory and starts the next plan from it.
- What Rust does: a robot without a move request in a tick has no commanded velocity and no
  remembered detour afterwards. The next plan starts from rest.
- Test: `nav::tick::only_robots_with_a_request_that_are_in_the_world_move`
- Parity: the detour of the first plan after a tick without a move, and its start velocity
  for a robot that was not seen or whose skill did not navigate.

### Small differences in the planner
- Kind: design
- TyrSharp: `Soccer/Navigation/Planner/Planner.cs:66-70`, `:84-88` and `:92-97`,
  `Soccer/Navigation/Planner/Planner.NearestFree.cs:61`, `Soccer/Robot/Robot.Obstacles.cs:77-83`
  at 568d84c
- What C# does and what Rust does:
  - The remembered detour point is the end of the trajectory to it in C#, the point itself
    in Rust. They differ by rounding, less than 0.01 mm.
  - C# logs a warning on every tick on which no detour reaches free space. Rust logs it at
    debug level.
  - The rings of the search for a free point go as far as the longer half of the field plus
    its boundary in C#. Rust stops at 128 rings as well, so that a field of a size that
    makes no sense cannot make a tick long. Rings are at least a robot radius apart, so on
    a field of the league the limit is never the nearer one.
  - `BallKeepOut::AtLeast` keeps the larger of its radius and the distance of the rules.
    The C# flags gave the distance of the rules even when the radius asked for was larger;
    its fixed radii, 230 and 60 mm, never are.
  - Where a robot can be is taken from `FieldGeometry::walled_area`, which fixes the wrong
    boundary on x that [base-msg.md](base-msg.md) lists.
- Parity: none in the reference data.

### A target that is not a number stops the robot
- Kind: design
- TyrSharp: `Soccer/Robot/Robot.Navigation.cs:89` at 568d84c
- What C# does: plans to it, and commands whatever comes out.
- What Rust does: brakes with the acceleration of the request and logs a warning. A robot
  whose own position is not a number is not planned. No velocity or point that is not a
  number leaves `nav::tick` or is kept for the next tick.
- Test: `nav::tick::a_target_that_is_not_a_number_stops_the_robot`,
  `nav::tick::nonsense_in_gives_numbers_out`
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
