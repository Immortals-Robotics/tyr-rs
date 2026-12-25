# base: messages

TyrSharp paths are at commit 568d84c. Entries marked "with the port of X" are ruled out by
the message types here, but the code that could still get them wrong does not exist yet, so
their test comes with it.

## Bugs

### Walls behind the goal lines ignore the vision packet
- Kind: bug
- TyrSharp: `Common/Data/Ssl/Vision/Geometry/FieldSize.cs:218` at 568d84c
- What C# does: when `boundary_width_goal_line` is missing it takes the division default,
  700 mm. The last fallback, the packet's own `boundary_width`, is never reached because the
  default is always set. A lab field with 250 mm margins gets walls 700 mm out.
- What Rust does: `FieldGeometry::from_required` uses the packet's `boundary_width`.
- Test: `base::field::tests::missing_goal_line_boundary_follows_the_packet`
- Parity: none on a field with 700 mm margins or with the field in the packet.

### Navigation limits x by the wrong boundary
- Kind: bug
- TyrSharp: `Soccer/Navigation/Obstacle/Map.cs:228`,
  `Soccer/Navigation/Planner/Planner.NearestFree.cs:94` and `:104`,
  `Soccer/Robot/Robot.Navigation.cs:110` at 568d84c
- What C# does: four copies of "field plus margin" use the touch line boundary on both axes.
  `FieldAccessArea` in `Soccer/FieldSizeExtensions.cs:102` uses the right one on each.
- What Rust does: `FieldGeometry::walled_area` is the one version.
- Test: `base::field::tests::each_wall_uses_its_own_boundary`
- Parity: navigation differs only when the two boundaries differ.

### `k_switch` from vision is ignored
- Kind: bug
- TyrSharp: `Vision/Data/BallParameters.cs:76` at 568d84c
- What C# does: with `UseVisionBallParameters` it takes both accelerations from vision and
  stores `KSwitch`, which nothing reads. `Vision/Trajectory/BallFlat.cs:41` gets the switch
  speed from `InertiaDistribution`, so vision's accelerations run with our own switch point.
- What Rust does: `BallModel::inertia_factor_from_k_switch` converts, `I = 1 / k - 1`.
- Test: `base::msg::world::tests::k_switch_sets_the_inertia`
- Parity: none by default. The option is off.

### The time of a referee state restarts with the countdown
- Kind: bug
- TyrSharp: `Referee/Referee.cs:55` at 568d84c
- What C# does: `State.Timestamp`, documented as the time of the transition, is also reset
  whenever `CurrentActionTimeRemaining` changes, which is on every packet of a timed action.
  It is the game controller's packet time, while soccer compares it with the vision time.
- What Rust does: `RefereeState::set_game` sets `since` only when the state changes, on the
  stack's clock.
- Test: `base::msg::referee::tests::since_ignores_the_countdown`
- Parity: mask `Timestamp`. Only a log line reads it (`Soccer/Plays/OurKickoff.cs:23`).

### Referee data is stale between transitions
- Kind: bug
- TyrSharp: `Referee/Runner.cs:58` at 568d84c
- What C# does: the state is published only when the game state, readiness, team or countdown
  changed. A new goalkeeper id or a change of side reaches soccer at the next transition.
- What Rust does: every `WorldFrame` carries the current `RefereeState`.
- Test: `referee` test `rules::keepers_sides_and_limits_follow_every_packet`
- Parity: goalkeeper and side can change earlier than in C#.

### No countdown reads as no time left
- Kind: bug
- TyrSharp: `Common/Data/Ssl/Gc/Referee.cs:105` at 568d84c
- What C# does: a missing `current_action_time_remaining` becomes 0. `Referee/Referee.cs:80`
  takes 0 as "time is up" and starts normal play, and `Soccer/Plays/OurFreekick.cs:29` takes
  it as "chip now".
- What Rust does: `action_time_left` is `None`.
- Test: `base::msg::referee::tests::default_claims_nothing` for the type, `referee` test
  `rules::no_countdown_is_not_time_up` for the behaviour
- Parity: restarts for which the game controller sends no countdown.

### Simulator feedback reaches both teams
- Kind: bug
- TyrSharp: `Sender/Simulator.cs:110`, `Soccer/TeamRunner.cs:158` at 568d84c
- What C# does: `RobotControlResponse` names no team, one socket receives it for both teams,
  and each `TeamRunner` applies all of it. When we run both teams, yellow 3 touching the
  ball also gives blue 3 ball contact.
- What Rust does: `Feedback` belongs to one team.
- Test: with the port of the simulator link in `io`
- Parity: `HasBallContact` when both teams run in simulation.

### Ball contact from the simulator never expires
- Kind: bug
- TyrSharp: `Soccer/TeamRunner.cs:103` at 568d84c
- What C# does: only robots with `HardwareStatus.IsValid()` are checked for age, which needs
  a `RobotInfo` packet, and the simulator sends none. The last contact stays for ever, and
  `Soccer/Robot/Robot.cs:79` prefers it over the sensors of a real robot.
- What Rust does: `RobotFeedback::time` covers every source and the link removes old entries.
- Test: with the port of the robot link in `io`
- Parity: `HasBallContact` after feedback stops.

### Manual kicks are a thousand times too weak
- Kind: bug
- TyrSharp: `Soccer/ManualControl.cs:457` and `:463` at 568d84c
- What C# does: writes m/s and metres into the `Kick` and `Chip` that the rest of the AI
  fills with mm/s and with device power.
- What Rust does: `ManualOrder` carries the same `Kick` as a command.
- Test: none; there is one type for it, so there is no second unit to test
- Parity: manual control is not compared.

### Simulator commands are in the wrong units
- Kind: bug
- TyrSharp: `Sender/Simulator.cs:55`, `:59` and `:77` at 568d84c
- What C# does: sends `Shoot` in mm/s as `kick_speed` (m/s), five times the chip power as a
  speed in m/s, and `DribblerSpeed`, which the GUI's slider labels m/s, as
  `dribbler_speed` (rpm).
- What Rust does: `Kick` and `Dribbler` state their units, so `io` can convert.
- Test: with the port of the simulator link in `io`
- Parity: every kick and chip in simulation.

## Design

### One snapshot
- Kind: design
- What C# does: vision, referee and field size arrive on separate channels, and the
  parameters of the ball model are mutable statics inside `Vision`.
- What Rust does: `WorldFrame` holds all of them for one moment.
- Parity: none

### A lost ball keeps its age
- Kind: design
- TyrSharp: `Common/Vision/Data/FilteredBall.cs:27` at 568d84c
- What C# does: predicting the ball also moves `LastVisibleTimestamp` forward, so its age is
  right only against the predicted time.
- What Rust does: `last_seen` is a fact and stays. The age is `frame.time - last_seen`.
- Parity: `LastVisibleTimestamp` of predicted balls.

### No ball acceleration
- Kind: design
- TyrSharp: `Common/Vision/Data/BallState.cs:22` at 568d84c
- What C# does: carries an acceleration that no trajectory reads. For a ball without a fitted
  kick it points along the velocity instead of against it: `Vision/Vision.cs:170` negates a
  value that is already negative.
- What Rust does: drops it. `BallModel` has positive decelerations, so there is no sign to
  get wrong.
- Parity: mask `Acceleration`.

### Mirroring is a half turn
- Kind: design
- What C# does: multiplies x by a side sign and leaves y alone, a reflection.
- What Rust does: turns by 180° about the centre, so left stays left. Anything that prefers
  one y side picks the other one, in world coordinates, when we defend +x.
- Parity: soccer is compared at scenario level only.

### The robot limit after cards is carried
- Kind: bug
- TyrSharp: `Common/Data/Ssl/Gc/TeamInfo.cs:56` at 568d84c
- What C# does: decodes `max_allowed_bots` and never reads it, so the AI keeps every robot
  on the field after a yellow or red card and collects a "too many robots" foul.
- What Rust does: `RefereeState::max_robots` carries the limit for both teams. Acting on it
  is the soccer port's job.
- Test: `base` test `messages_record::a_full_world_frame_round_trips` covers the field; the
  behaviour needs a soccer scenario test.
- Parity: none in `base`.
