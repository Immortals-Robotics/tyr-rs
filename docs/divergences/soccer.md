# soccer

The AI: plays, role assignment, knowledge, tactics and skills. TyrSharp paths are at commit
568d84c. C++ Tyr is named where it shows what was meant.

Soccer has no numeric parity with TyrSharp. Its tests assert rules, geometry and safety;
tuned behaviour is compared by scenario statistics once the in-process simulator driver
exists. The entries under "Bugs" each have a test that fails with the C# behaviour. The
section "Open questions" at the end lists what looks doubtful in C# and was kept.

## Design

### One step function, state in one struct
- Kind: design
- TyrSharp: `Soccer/Ai.cs`, `Soccer/Context.cs`, `Soccer/TeamRunner.cs` at 568d84c
- What C# does: an `Ai` object per team with an `AsyncLocal` context; plays, roles, tactics
  and skills are class hierarchies created anew each tick or kept in dictionaries.
- What Rust does: `soccer::tick(state, input, cfg, jobs, out)`. Roles are one enum, a
  tactic's memory is one enum per robot, skills are free functions that fill an `Order`,
  knowledge is computed once per tick into `Know`. `soccer::State` derives `Record`, so the
  AI can be reloaded with its state.
- Test: `soccer/tests/game.rs::the_same_inputs_give_the_same_outputs`
- Parity: none by itself.

### Navigation runs inside the soccer tick
- Kind: design
- TyrSharp: `Soccer/Robot/Robot.Navigation.cs` at 568d84c
- What C# does: each skill calls `robot.Navigate`, which plans at once.
- What Rust does: skills write a `nav::Request` per robot, and `soccer::tick` calls
  `nav::tick` once for all of them. `soccer::Config` holds `nav::Config`, and
  `soccer::State` holds `nav::State`.
- Test: none
- Parity: none.

### The world is predicted with the commands we sent
- Kind: design
- TyrSharp: `Soccer/Ai.cs` (`UpdateContext`), `Common/Vision/Data/FilteredRobot.cs:20-48` at
  568d84c
- What C# does: ticks on each vision frame and predicts to `VisionTime +
  VisionPredictionTime`.
- What Rust does: ticks at a fixed 100 Hz on the newest world. The target time is
  `world.time + cfg.prediction + (time this frame has waited)`. A frame waits from its
  arrival (`Input::world_arrival`) to the tick, so one that arrives between two ticks or is
  used for a second tick is predicted further. The history of sent commands is part of
  `soccer::State`.
- Test: `soccer::predict::tests::a_frame_waits_from_its_arrival_on`,
  `the_prediction_is_where_the_robot_will_be_however_often_frames_come`
- Parity: positions differ by what the robot moves within a tick.

### Roles are compared by what they are, not by their parameters
- Kind: design (see the bug "Stickiness never applies to supporters and markers")
- TyrSharp: `Soccer/Role/*.cs`, `Soccer/Ai.cs:199` at 568d84c
- What C# does: record equality on the role decides whether a robot keeps its tactic.
- What Rust does: a role has a `RoleKey` (kind and slot). A robot keeps its tactic state
  while the key is the same, and the tactic reads the role's present parameters each tick.
- Test: `soccer::role::tests::a_role_keeps_its_key_when_its_parameters_change`
- Parity: see the bug.

### Free kicks from a playbook
- Kind: design. TyrSharp has nothing like it; it always chips towards the best zone.
- C++ Tyr: `source/soccer/plays/strategy.cpp`, `helpers/strategy_weight.cpp`,
  `data/strategy.ims` at ebb81c6, and the editor `Immortals-Robotics/Startegy`
- What C++ does: a play has an area for the ball, a weight, and a path of waypoints for each of
  the roles dmf, lmf, rmf and attack. It uses the last two waypoints of a path. The kicker
  goes once the receivers are on their last leg and 3 s have passed, or after 4.5 s. The
  attack role's last waypoint is the kick's target, and its `tolerance` is the kick's
  strength: speed over 100 for a flat kick, a number without a unit for a chip.
- What Rust does: the crate `playbook` says what a play is and what is wrong with one, and
  `soccer::script` runs it.
  - A play is configuration (`soccer.plays.list`), so a recording has it and a replay
    repeats it. The random choice is state.
  - Any robot can be any runner: the assignment gives a start to whoever costs least. Once
    they run nobody swaps. A play says how many runners and defenders it has.
  - The kick has a target and the speed there, or how much of the way it flies. The ball
    model gives the kick and how long the ball takes.
  - Runners arrive with the ball: each sets off when its way takes as long as is left until
    then. The kick is ordered when the longest run left takes as long as the ball, or when
    the time for the free kick is nearly up.
  - While the ball is on its way to the runner that it is for nobody else goes for it, and
    the play ends when an opponent gets it.
  - The runners line up during the stop and the ball placement before the free kick, when
    the game controller announces it (`next_command`).
  - A play with a fault, such as a runner in a penalty area, is never chosen.
  - What a robot does after its run keeps the meaning of C++'s `afterlife`: wait for the ball
    (1), stay in the way (3), or nothing (0, and 2, which C++ treats like 0).
- The 13 plays of C++ are in `data/config.toml` with their names and weights, turned by 180°
  since they were drawn for a team that attacks -x. Paths keep the two waypoints that were
  used. Points in or too close to the penalty area were moved to its edge, where the robots
  could at most get. The flat kicks' speeds are estimates of what the old numbers gave at the target.
- Try one: `tyr try --play Sade_chip_tigers`.
- Test: `soccer/tests/game.rs::a_play_sends_ball_and_runners_to_the_same_place` and the five
  after it, `tyr/tests/tryout.rs`
- Parity: none.

### Tick counts are times
- Kind: design
- TyrSharp: `Soccer/Tactics/Defender.cs:171` (10 ticks),
  `Soccer/Knowledge/Knowledge.AttackerDecision.cs:99` (30 ticks) at 568d84c
- What C# does: counts ticks of about 16 ms.
- What Rust does: `Duration`s compared with the tick's time: 160 ms for the diving
  defender, 480 ms for pass or shoot.
- Test: `soccer::know::attack::tests::a_choice_is_held_for_a_time_and_not_for_a_number_of_ticks`,
  `soccer::tactics::defender::tests::the_diver_changes_only_after_the_other_was_closer_for_a_while`
- Parity: none at 60 Hz.

### Kicks carry units
- Kind: design
- TyrSharp: `Soccer/Robot/Robot.cs:41`, `Data/config.toml` (chip "speeds" 35, 80, 150 next to
  code defaults of 2000) at 568d84c
- What C# does: a flat kick is a speed in mm/s; a chip is a "power" whose meaning depends on
  the sender.
- What Rust does: `Kick::Flat { speed }` in mm/s and `Kick::Chip { distance }` in mm to the
  first touchdown. The tuned powers are converted with the simulator's rule (power / 20 m/s
  at 45 degrees): 35 gives 312 mm, 80 gives 1631 mm, 150 gives 5734 mm.
- Test: none
- Parity: the real distances need measuring on the robots (see "Open questions").

### A robot can do everything unless the config says otherwise
- Kind: design
- TyrSharp: `Soccer/Robot/PhysicalStatus.cs:6-9` at 568d84c
- What C# does: the default `PhysicalStatus` has no dribbler, no flat kick and no chip, so
  a robot missing from the config can do nothing.
- What Rust does: `RobotCaps` defaults to all three present.
- Test: `soccer::cfg::tests::defaults_load`
- Parity: none with a complete config.

### Manual orders and halts are arbitrated in the shell
- Kind: design (see the bug "Manual mode ignores the referee's halt")
- TyrSharp: `Soccer/Ai.cs` (`Process`), `Soccer/ManualControl.cs` at 568d84c
- What C# does: manual mode replaces the whole AI of a team.
- What Rust does: each robot has an owner. Soccer computes a command for AI and manual
  robots alike and gives no role to a manual one; a benched robot gets no command from
  soccer. `tyr::safety` decides what is sent.
- Test: `soccer/tests/game.rs::manual_and_benched_robots_take_no_role`
- Parity: none.

### The older interception is gone
- Kind: design
- TyrSharp: `Soccer/Skills/InterceptBall.cs` at 568d84c
- What C# does: keeps the older skill for manual control only.
- What Rust does: the manual `Intercept` order uses the one interception.
- Test: none
- Parity: manual control only.

### A free kick is taken without a countdown too
- Kind: design
- TyrSharp: `Soccer/Plays/OurFreekick.cs:29` at 568d84c
- What C# does: waits for a pass and only chips the ball forward when the game controller's
  remaining time is under 2 s. Without a countdown from the game controller it never does.
- What Rust does: also chips after 3 s in the state.
- Test: `soccer::plays::tests::a_free_kick_is_taken_without_a_countdown`
- Parity: only without a countdown.

### Our kickoff keeps our robots in our half
- Kind: design
- TyrSharp: `Soccer/Robot/Robot.Obstacles.cs:48` at 568d84c
- What C# does: closes the opponent half only in their kickoff. C++ closed it in ours too.
- What Rust does: in any kickoff every robot gets `avoid_opp_half` and a target at least 50 mm
  behind the line, the kicker until the whistle only. The others stay out of the centre circle
  too, which the rules ask for and C# does not. The circle is taken to be round the ball, so
  with the ball put down 0.4 m off the middle a robot can stand a few centimetres inside it.
- Test: `soccer/tests/game.rs::at_a_kickoff_everyone_stays_in_our_half`
- Parity: our kickoff only.

### No kick while the ball may not be touched
- Kind: design
- TyrSharp: several tactics at 568d84c
- What C# does: each tactic checks the referee state where its author thought of it.
- What Rust does: the frame removes the kick of every robot while `Game::may_touch_ball()`
  is false, and removes kick and dribbler that the robot's hardware lacks.
- Test: `soccer/tests/game.rs::nobody_kicks_while_the_ball_may_not_be_touched`
- Parity: none where C# was right.

### Gaps towards the goal are computed, not sampled
- Kind: design
- TyrSharp: `Soccer/Knowledge/OpenAngle.cs:73` at 568d84c
- What C# does: samples the goal mouth at 100 directions.
- What Rust does: sorts the covered intervals and takes the widest gap between them.
- Test: `soccer::know::open_angle::tests::the_gap_is_free_the_widest_and_the_same_in_a_mirror`
- Parity: up to 2% of the mouth's angle.

### Each aiming user smooths its own open angle
- Kind: design
- TyrSharp: `Soccer/Knowledge/OpenAngle.cs:198` at 568d84c
- What C# does: one median filter per robot id is fed by every call for that robot,
  including the attacker decision for the ball's position and for pass targets, so centres
  seen from different places are mixed.
- What Rust does: `open_angle::to_goal` is pure and the user keeps a `CenterFilter` of ten
  samples (100 ms at 100 Hz instead of 160 ms).
- Test: `soccer::know::open_angle::tests::the_filter_ignores_a_flicker`
- Parity: the aim follows a new gap sooner.

### Interception samples stand still on the field
- Kind: design
- TyrSharp: `Soccer/Knowledge/BallInterception.cs:154` at 568d84c
- What C# does: samples the ball at now + k x 50 ms, so the candidate points move with the
  ball every tick (up to 150 mm at 3 m/s).
- What Rust does: samples now (or the touchdown) and then whole 50 ms steps of the clock.
- Test: `soccer::know::intercept::tests::the_meeting_point_stands_still_while_the_robot_follows_the_plan`
- Parity: a steadier target.

### Travel time starts from the commanded velocity
- Kind: design
- TyrSharp: `Soccer/Skills/InterceptV2.cs:142` at 568d84c
- What C# does: field robots use the filtered velocity, the keeper the commanded one.
- What Rust does: always the commanded one, which navigation starts from too.
- Test: none
- Parity: slightly shorter times while accelerating.

### A ball at rest can be intercepted
- Kind: design
- TyrSharp: `Soccer/Knowledge/BallInterception.cs:80` at 568d84c
- What C# does: no plan; the robot goes 500 mm behind the ball.
- What Rust does: a plan at the ball, approached from the robot's side.
- Test: `soccer::know::intercept::tests::meets_a_ball_at_rest_where_it_lies`
- Parity: mostly manual control; the attacker kicks slow balls instead.

### Destinations keep the robot off the wall and out of the areas
- Kind: design
- TyrSharp: `Soccer/Knowledge/BallReceiving.cs:159`, `Soccer/Skills/MarkToBall.cs:19`,
  `Soccer/Skills/MarkToGoal.cs:53`, `Soccer/Knowledge/Knowledge.AttackerDecision.cs:116` at
  568d84c
- What C# does: allows a receiving robot's centre up to the wall, gives marking targets in
  our penalty area or off the field and leaves them to navigation, and relies on zone
  scores to keep pass receivers in legal places.
- What Rust does: receiving destinations stay a robot radius from the walls; marking
  targets are moved onto the field and to the edge of our area; no pass goes to a target
  off the field, within a robot radius of a penalty area, or to the goalkeeper.
- Test: `soccer::know::receive::tests::a_legal_destination_is_legal`,
  `soccer::skills::defend::tests::markers_stand_between_the_opponent_and_what_it_wants`,
  `soccer::know::attack::tests::nobody_passes_to_where_the_ball_may_not_be_received`
- Parity: only for such targets.

### Capture brakes on contact
- Kind: design
- TyrSharp: `Soccer/Skills/CaptureBall.cs:40` at 568d84c
- What C# does: navigates to the current position, so a moving robot overshoots and backs
  up, away from the ball.
- What Rust does: brakes straight to rest.
- Test: `soccer::skills::receive::tests::capture_turns_first_then_drives_in_then_holds`
- Parity: no backing off after contact.

### A slow ball in a penalty area is approached along the line to it
- Kind: design
- TyrSharp: `Soccer/Knowledge/BallReceiving.cs:259` at 568d84c
- What C# does: for a spot within 100 mm of the ball it uses the direction of any non-zero
  velocity, which for a resting ball is noise.
- What Rust does: below 50 mm/s it uses the line from the robot's spot to the ball.
- Test: none
- Parity: the target outside the area does not jump.

### One-touch assumes the kick's own speed
- Kind: design
- TyrSharp: `Soccer/Skills/OneTouch.cs:71` at 568d84c
- What C# does: the redirect model always adds `ShootK` = 4000 mm/s, whatever the kick.
- What Rust does: uses the speed of a flat kick; the 4000 stays as config for chips.
- Test: `soccer::skills::kick::tests::a_redirected_ball_goes_to_the_target`
- Parity: at a 6000 mm/s kick the correction is about two thirds.

### The kick is armed only with the ball in front
- Kind: design
- TyrSharp: `Soccer/Skills/KickBall.cs:68`, `Soccer/Knowledge/Knowledge.AttackerDecision.cs:216-218`
  at 568d84c
- What C# does: arms on the facing alone, also beside the ball or on its far side, and
  orders a 1 mm/s kick when the robot is more than 400 mm from the ball.
- What Rust does: also wants the ball ahead and within a robot radius of the kick's line,
  or reported at the dribbler; far from the ball it orders no kick.
- Test: `soccer::skills::kick::tests::the_kick_is_armed_only_behind_the_ball_and_facing_the_target`,
  `soccer::know::attack::tests::a_shot_goes_between_the_posts_and_only_from_close_by`
- Parity: the kicker stays unarmed on the way round the ball.

### Circling: the way round is remembered
- Kind: design
- TyrSharp: `Soccer/Tactics/CircleBall.cs:156` at 568d84c
- What C# does: takes the shorter way anew each tick, so noise flips it when the robot is
  opposite its goal.
- What Rust does: keeps its way while more than 150 degrees are left.
- Test: `soccer::tactics::circle_ball::tests::opposite_the_goal_noise_does_not_change_the_way`
- Parity: only near the opposite point.

### Which defender dives is held in time and for both alike
- Kind: design
- TyrSharp: `Soccer/Tactics/Defender.cs:171` at 568d84c
- What C# does: 10 ticks of hysteresis that only favour defender 1; a switch away from
  defender 2 is immediate. Each defender's tactic counts for itself, so after one of them
  was replaced the two can disagree: both dive, or neither.
- What Rust does: either one keeps the dive until the other has been closer to the path for
  160 ms. The choice is made once per tick and both read it (`tactics::Team`).
- Test: `soccer::tactics::defender::tests::the_diver_changes_only_after_the_other_was_closer_for_a_while`
- Parity: symmetric in y; a switch from 2 to 1 can come 160 ms later.

### The two ball placers share their phases
- Kind: design
- TyrSharp: `Soccer/Tactics/BallPlacement.cs:34-55` at 568d84c
- What C# does: each placer has a state machine of its own. They agree only as long as both
  were created in the same tick; a placer that is replaced, or lost by vision for a moment,
  starts again from idle and lines up while its partner still carries the ball.
- What Rust does: one copy of the phases for both, advanced once per tick
  (`tactics::Team`). Release ends when both robots are clear of the ball. A ball that ends
  up on the target while the robots line up is left there.
- Test: `soccer::tactics::placement::tests::a_placer_that_takes_over_in_a_carry_carries_on`,
  `soccer::tactics::placement::tests::a_ball_that_ends_up_on_the_target_is_not_lined_up_for`
- Parity: none while both placers keep their roles.

### Circling starts again when the kick direction changes
- Kind: design
- TyrSharp: `Soccer/Role/CircleBall.cs:9-25` at 568d84c
- What C# does: the role is a record that holds the target, so a new target makes a new
  tactic, which starts with the approach. A target that moves a little every tick (a pass
  receiver) restarts it every tick.
- What Rust does: the role's key leaves the target out, so the tactic lives on. When the
  robot is about to kick and stands more than three kick angles off the line that is asked
  for now, it goes round the ball again.
- Test: `soccer::tactics::circle_ball::tests::a_kick_in_another_direction_starts_with_going_round_again`
- Parity: no restart for small changes of the target.

### A placed ball is never kicked
- Kind: design
- TyrSharp: `Soccer/Tactics/BallPlacement.cs:59` at 568d84c
- What C# does: tests "stuck" before "placed", so a placed ball near a post would be kicked
  at 3000 mm/s.
- What Rust does: "placed" wins, and no order kicks within 150 mm of the target.
- Test: `soccer::tactics::placement::tests::orders_are_finite_apart_and_never_kick_a_placed_ball`
- Parity: only for targets near walls or posts.

### Smaller placement changes
- Kind: design
- TyrSharp: `Soccer/Tactics/BallPlacement.cs:316-459` at 568d84c
- What C# does: the receiver stands one robot radius behind the target; slot 2 may kick a
  rolling ball again next to the receiver; slot 1 halts during the wall kick, even in the
  way; the finished state uses the full 550 mm keep-out, which covers slot 1's own 600 mm
  target; release ends within 20 mm of both final positions; a redo starts at 80 mm
  although the idle state accepts 100 mm.
- What Rust does: the receiver's front plus the ball radius puts the ball on the target;
  slot 2 stands still once the ball is within 1 m; slot 1 moves out if closer than 400 mm;
  the finished state keeps 500 mm to the robot's edge, with the robots 700 and 900 mm from
  the ball; release ends when both are that far; one 100 mm threshold for both.
- Test: none
- Parity: millimetres at the receiver; otherwise as described.

### Dead code and unused settings are not ported
- Kind: design
- TyrSharp: at 568d84c: `Knowledge.Marking.cs:129-138` and `Knowledge.Defense.cs:34`
  (`MarkMap`, never written, weight 0); `Zone.cs:101-128`, `:163-196` and
  `Knowledge.Marking.cs:85-111` (one-touch and own-goal-pass scores, cancelled by
  `max(k * s, s)`); `Knowledge.Defense.cs:69-74`; `BallPrediction.cs`
  (`CalculateBallRobotReachTime`, no caller); `BallReceiving.cs:61-117`, `:195`, `:234` (no
  callers) with `ExpectedVisionDeviationSeconds`, `MaxProjectionDistanceMm`,
  `OrientationLockDistanceMm`; `BallInterception.cs` `HorizonStepSeconds`;
  `Knowledge.AttackerCost.cs:22-31` (cost cache); `KickBall.cs:37`, `:60-63`;
  `DefenceWall.cs:11`, `:19-24`, `:45-59`; `CircleBall.cs:25`, `:76-83`, `:167`
  (`NearDistanceOverride`); `MarkToGoal.cs:46-49`; `Goalie.cs:23`
  (`GoalieDiveInterceptionOffset`); `Defender.cs:62-68`; the steering helpers duplicated in
  `TurnAndShoot.cs` and `DribbleToDirection.cs`; the duplicated diver and partner branches
  of `Defender.cs:180-226`; `BallPlacement.cs:38-40`.
- What C# does: carries them.
- What Rust does: leaves them out, and writes what was duplicated once.
- Test: none
- Parity: none.

## Bugs

In the order of the layers: the frame, knowledge, skills, tactics.

### A sent command counts from the tick after it and the last one not at all
- Kind: bug
- TyrSharp: `Common/Vision/Data/FilteredRobot.cs:28-39` at 568d84c
- What C# does: walks the command history and moves the robot by `command * (time of this
  command - time of the previous one)`. Each command is applied to the interval before it
  was sent, and the interval from the last command to the target time is not applied.
- What Rust does: a command holds from its own time until the next one, and the last one
  until the target time.
- Test: `soccer::predict::tests::a_command_holds_until_the_next_one`
- Parity: predicted positions differ by about one tick of motion while accelerating.

### Stickiness never applies to supporters and markers
- Kind: bug
- TyrSharp: `Soccer/Ai.cs:199`, `Soccer/Role/Supporter.cs`, `Soccer/Role/Mark.cs` at 568d84c
- What C# does: compares roles with record equality. A `Supporter` holds a `Zone` object
  that is rebuilt every tick and a `Mark` holds a robot snapshot, so both are never equal to
  themselves a tick later: the 200 ms bonus for keeping a role is lost and the tactic is
  created anew each tick.
- What Rust does: compares `RoleKey`s.
- Test: `soccer::role::tests::a_role_keeps_its_key_when_its_parameters_change`
- Parity: supporters and markers swap less.

### Manual mode ignores the referee's halt
- Kind: bug
- TyrSharp: `Soccer/Ai.cs` (`Process` returns before the play is chosen) at 568d84c
- What C# does: a manually driven robot moves during HALT.
- What Rust does: the shell's arbiter halts it unless the operator has set the override
  (`tyr::safety::arbitrate`); soccer only computes the command.
- Test: `tyr::safety` tests
- Parity: none in play.

### Their-penalty waiters stand between the ball and our goal
- Kind: bug
- TyrSharp: `Soccer/Tactics/PenaltyWait.cs:30-31` at 568d84c
- What C# does: waits at `SideSign * 5000`, which is in front of the ball on our side, where
  the rules want every robot 1 m behind the ball. The y places are `(index - 1) * 800 -
  2000`, which runs off the field with eleven robots.
- What Rust does: stands 1.2 m behind the ball (further from the goal that is shot at), and
  spreads the robots over the width that there is.
- Test: `soccer::tactics::tests::penalty_waiters_stand_behind_the_ball_on_the_field`
- Parity: other places in every penalty.

### A defensive supporter went to its zone's attacking point
- Kind: bug
- TyrSharp: `Soccer/Tactics/Supporter.cs:14` at 568d84c
- What C# does: always goes to `Zone.BestPosOffence`, also for a zone picked by its defence
  score.
- What Rust does: the role says which of the two points is meant.
- Test: `soccer::tactics::tests::a_defensive_supporter_goes_to_the_defence_point`
- Parity: none while both points are the zone's centre, as they are today.

### Several supporters were sent to the same zone
- Kind: bug
- TyrSharp: `Soccer/Plays/NormalPlay.cs:84`, `Stop.cs:83`, `TheirFreeKick.cs:58`,
  `TheirKickoff.cs:70` at 568d84c
- What C# does: when the zone lists run out, every further supporter gets `Zones[0]`; a
  zone can also be taken once from the offence list and once from the defence list.
- What Rust does: a zone is given to one supporter. With no zone left there is no further
  supporter role.
- Test: `soccer::plays::tests::no_two_supporters_share_a_zone`
- Parity: only with more supporters than usable zones.

### With few robots nobody played the ball
- Kind: bug
- TyrSharp: `Soccer/Role/Defender.cs:15`, `Soccer/Role/Attacker.cs:22`,
  `Soccer/Role/CircleBall.cs:11`, `Soccer/RoleAssignment/RoleAssignmentSolver.cs:67-68` at
  568d84c
- What C# does: open play, kickoff and free kick require the keeper and two defenders, and a
  required role left empty costs by its importance: defender 10, attacker 5, restart kicker
  1. With three robots or fewer the defenders are filled and nobody attacks, takes our
  kickoff or takes our free kick.
- What Rust does: when there are too few robots for the required roles, a play that has the
  ball to play gives up the second defender, then the first. The keeper stays. The one
  exception: a lone field robot that has just taken a restart may not play the ball, so it
  defends until it may.
- Test: `soccer::plays::tests::with_few_robots_the_ball_is_still_played`,
  `soccer/tests/game.rs::with_three_robots_one_still_goes_for_the_ball`,
  `soccer/tests/game.rs::a_lone_field_robot_defends_after_its_own_free_kick`
- Parity: only with three robots or fewer.

### At our kickoff the ninth to eleventh robot had no role
- Kind: bug
- TyrSharp: `Soccer/Plays/OurKickoff.cs:42-51` at 568d84c
- What C# does: the play names eight roles; the supporters that would take the other robots
  are commented out. A robot without a role stands where it is, which after a stop can be
  in the opponent half, where no robot of ours may be at our kickoff.
- What Rust does: the robots that are left get the zones of our half that defend best.
- Test: `soccer/tests/game.rs::every_robot_on_the_field_gets_one_role_and_no_role_is_given_twice`,
  `soccer/tests/game.rs::at_a_kickoff_everyone_stays_in_our_half`
- Parity: only with more than eight robots.


### Without the keeper a field robot lost its role
- Kind: bug
- TyrSharp: `Soccer/Knowledge/Knowledge.cs:15`, `Soccer/Plays/Stop.cs:37` (and the same loop
  in the other plays), `Soccer/Ai.cs:215` at 568d84c
- What C# does: sizes the formation by the robots it sees and always starts it with the
  keeper. When the referee's keeper id is not on the field nobody can take that role, and
  the last robot of the formation gets none. A robot without a role is halted where it
  stands, also inside a keep-out of the game state.
- What Rust does: sizes the formation for the field robots plus the keeper whether it plays
  or not; that covers a keeper driven by hand too, which C# cannot have (its manual mode
  halts everyone else). A robot that still has no role stands where it is through
  navigation, so the keep-outs of the game state move it, and halts only in a halt or
  timeout.
- Test: `soccer/tests/game.rs::without_the_keeper_every_other_robot_still_has_a_role`,
  `soccer/tests/game.rs::a_robot_the_play_has_no_use_for_still_obeys_the_rules`
- Parity: only without the keeper, or with more robots than a play has roles.

### A supporter counted itself among the crowd of its zone
- Kind: bug
- TyrSharp: `Soccer/Knowledge/Zone.cs:50-56` at 568d84c
- What C# does: a zone with more than two of our robots scores 0, and the supporter that
  stands in it counts. A supporter that joins two other robots in its zone empties the
  zone's score, is sent elsewhere, the score returns, and it comes back.
- What Rust does: robots whose last role was supporter do not count; no two supporters get
  the same zone anyway.
- Test: `soccer/tests/game.rs::with_a_ball_at_rest_the_roles_settle`
- Parity: supporters stay where C# moved them around.

### A robot that cannot kick took the restart
- Kind: bug
- TyrSharp: `Soccer/Role/CircleBall.cs:27-32`, `Soccer/Role/PenaltyKicker.cs:16-21` at 568d84c
- What C# does: the roles that take a kickoff, free kick or penalty cost the travel time to
  the ball and nothing else, so the nearest robot takes it also when its kicker is broken.
- What Rust does: adds `know.attack.no_kick_penalty` for a robot without a flat kick (for
  kickoff and free kick: without a chip either), as the attacker's cost does.
- Test: `soccer/tests/game.rs::a_robot_that_cannot_kick_does_not_take_the_restart`
- Parity: none while every robot can kick.

### The kicker of a restart could touch the ball twice
- Kind: bug
- TyrSharp: `Soccer/Plays/NormalPlay.cs:16`, `Soccer/Role/Attacker.cs:24-27` at 568d84c
- What C# does: nothing remembers who took a kickoff or free kick. When the ball is in play
  the nearest robot becomes the attacker, and that is the kicker whose kick was short. The
  rules call that a double touch: the kicker may not touch the ball again before another
  robot has.
- What Rust does: remembers the robot that was at the ball during our restart until another
  robot has been at the ball or the game stops, and gives it no attacker role until then. A
  ball that only passes by another robot, or flies over the wall, does not count.
- Test: `soccer/tests/game.rs::the_kicker_of_a_restart_leaves_the_ball_to_the_others`,
  `soccer/tests/game.rs::another_robot_at_the_ball_frees_the_kicker_of_a_restart`,
  `soccer/tests/game.rs::a_robot_on_its_way_to_a_restart_was_not_its_kicker`
- Parity: after a short restart kick another robot goes for the ball.

### The keeper could not clear a saved penalty
- Kind: bug
- TyrSharp: `Soccer/Robot/Robot.Obstacles.cs:78`, `Soccer/Skills/KickBall.cs:48` at 568d84c
- What C# does: while the referee's state keeps robots away from the ball, the stop radius
  replaces the kick skill's own ball keep-out. During their penalty that includes our
  keeper, the one robot that may play the ball, so it circles a saved ball at 550 mm.
- What Rust does: the keeper's clearance asks navigation for exactly the kick skill's
  radius (`BallKeepOut::Exactly`).
- Test: `soccer::tactics::goalie::tests::clears_a_saved_penalty_from_close_by`
- Parity: only during their penalty, with the ball at rest in our area.

### Robots block what lies between their tangents
- Kind: bug
- TyrSharp: `Soccer/Knowledge/OpenAngle.cs:164` at 568d84c
- What C# does: takes `atan(90 / distance)` as half the angle a robot covers. That is too
  small: 42 degrees instead of 64 at 100 mm.
- What Rust does: `asin(radius / distance)`, and 90 degrees when the point is inside the
  robot.
- Test: `soccer::know::open_angle::tests::a_robot_covers_everything_between_its_tangents`
- Parity: gaps beside a close robot are narrower; no visible change beyond about 1 m.

### The middle of an open goal is its angular middle
- Kind: bug
- TyrSharp: `Soccer/Knowledge/OpenAngle.cs:70` at 568d84c
- What C# does: with nobody in the way, the centre is the direction to the middle of the
  goal line. From the wing that is not the middle of the visible angle, and the aim jumps
  as soon as one robot covers a sliver.
- What Rust does: the centre is always halfway between the ends of the gap.
- Test: `soccer::know::open_angle::tests::an_empty_field_leaves_the_whole_mouth`
- Parity: the aim from the wing shifts slightly towards the near post.

### Robots beyond the goal line do not block a shot
- Kind: bug
- TyrSharp: `Soccer/Knowledge/OpenAngle.cs:46-66` (the two loops over the robots) at 568d84c
- What C# does: every robot in line with the goal counts, also one parked behind it.
- What Rust does: ignores a robot that is entirely beyond the goal line.
- Test: `soccer::know::open_angle::tests::robots_that_are_not_in_the_way`
- Parity: only with robots off the field behind the goal.

### At a kickoff the zones of our own half are used
- Kind: bug
- TyrSharp: `Soccer/Knowledge/Zone.cs:38` at 568d84c (audit S3)
- What C# does: skips the zones with x < 0 whatever side we play on. With our goal at -x
  that skips our half and offers the opponents'. C++ multiplies by the side sign.
- What Rust does: skips every zone whose centre is not at least a robot radius inside our
  half.
- Test: `soccer::know::zones::tests::a_kickoff_offers_only_our_half`
- Parity: supporters at a kickoff stand in our half on either side.

### Zones that must not be used are not offered
- Kind: bug
- TyrSharp: `Soccer/Knowledge/Knowledge.Zone.cs:42` at 568d84c
- What C# does: queues zones with score -1 too (penalty areas, wrong half at a kickoff), so
  a coarse grid sends a supporter there. C++ drops negative scores.
- What Rust does: leaves them out of both orderings, with a margin of one robot radius
  around the penalty areas.
- Test: `soccer::know::zones::tests::the_grid_covers_the_field_once_and_its_points_are_allowed`
- Parity: none with the 6 x 4 grid outside a kickoff.

### The view of our goal is not measured across the seam at 180 degrees
- Kind: bug
- TyrSharp: `Soccer/Knowledge/Zone.cs:83` and `:150` at 568d84c
- What C# does: subtracts the directions to the posts without wrapping. In front of the
  goal at -x a view of 13 degrees becomes 347, which counts as wide open.
- What Rust does: uses the wrapped difference.
- Test: `soccer::know::zones::tests::our_goal_does_not_look_wide_across_the_seam`
- Parity: practically none with division A and B goals.

### Marking costs seconds
- Kind: bug
- TyrSharp: `Soccer/Knowledge/Knowledge.Marking.cs:133`, used as seconds in
  `Soccer/Role/Mark.cs:24` at 568d84c
- What C# does: `(distance - 500 mm) / 10000`, clamped to 0..1, is read as seconds and
  compared with the reach times of other roles: a robot at 10 m/s.
- What Rust does: the bang-bang time to the marking point with the normal profile.
- Test: `soccer::know::threats::tests::marking_costs_the_time_to_get_there`
- Parity: distance counts several times more for a marker, so the nearest robot gets the
  mark more often.

### A ball that stops short is not a shot
- Kind: bug
- TyrSharp: `Soccer/Knowledge/Knowledge.Defense.cs:45` and `:116` at 568d84c
- What C# does: extends the ball's velocity as a straight line without friction, and takes
  the reach time as distance to the goal centre over present speed, for a ball going any
  way.
- What Rust does: `base::ball` gives the moment and place where the ball crosses the goal
  line. A ball that comes to rest before it is no shot.
- Test: `soccer::know::defense::tests::the_keeper_clears_a_ball_that_stops_in_front_of_the_goal`,
  `soccer::know::defense::tests::what_is_no_shot_at_the_goal`
- Parity: the keeper and the defenders no longer dive for a slow ball that will not arrive;
  dives at slow balls start a little later.

### A robot that is early gets a plan
- Kind: bug
- TyrSharp: `Soccer/Knowledge/BallInterception.cs:192` at 568d84c
- What C# does: rejects the best plan when |slack| > 0.45 s. Late candidates are dropped
  before (line 181), so this only rejects robots that are early: a robot standing where a
  chip will land gets no plan.
- What Rust does: has no such limit.
- Test: `soccer::know::intercept::tests::a_robot_can_wait_where_a_chip_lands`
- Parity: robots wait at a landing point.

### A plan moved out of a penalty area has the right time
- Kind: bug
- TyrSharp: `Soccer/Knowledge/BallInterception.cs:161` at 568d84c
- What C# does: moves the destination to the edge of the area but keeps the sample's time.
  The ball passed the edge earlier, or never comes there, so the robot looks in time when
  it is late.
- What Rust does: recomputes when the ball is at the moved position, and drops the
  candidate when the ball does not pass within a robot radius of it.
- Test: `soccer::know::intercept::tests::a_plan_moved_out_of_the_penalty_area_has_the_time_the_ball_is_there`
- Parity: no plan for a ball that stays in a penalty area.

### The keeper's plan does not count time the ball spends behind the goal line
- Kind: bug
- TyrSharp: `Soccer/Knowledge/BallInterception.cs:223` at 568d84c
- What C# does: samples beyond the goal line are projected back onto it with their later
  time, so the slack is inflated, and the keeper's objective prefers slack.
- What Rust does: uses the time the ball is at the projected point.
- Test: `soccer::know::intercept::tests::the_keeper_does_not_count_the_time_the_ball_spends_in_the_goal`
- Parity: more often no plan for shots that cannot be saved, so the tactic's fallback runs.

### The keeper also prefers an early meeting
- Kind: bug
- TyrSharp: `Soccer/Knowledge/BallInterception.cs:292` at 568d84c
- What C# does: the keeper maximises the objective, but the early bonus is still
  subtracted, which rewards late meetings. The config text says "bias toward earlier
  interceptions".
- What Rust does: one objective, higher is better, with the bonus added for all.
- Test: `soccer::know::intercept::tests::earlier_is_better_for_everyone`
- Parity: the keeper meets shots further from the line. Worth watching in simulation.

### No meeting under a ball that bounces over the robot
- Kind: bug
- TyrSharp: `Soccer/Knowledge/BallInterception.cs:154` at 568d84c
- What C# does: checks the height only for the current hop. After the first touchdown every
  sample counts, also in the middle of a 220 mm second hop.
- What Rust does: skips every sample above 120 mm.
- Test: `soccer::know::intercept::tests::does_not_meet_a_ball_that_bounces_over_the_robot`
- Parity: long chips are met at a touchdown or after the high hops.

### Leaving the penalty area never leads into the goal
- Kind: bug
- TyrSharp: `Soccer/Knowledge/BallReceiving.cs:264` and `:277` at 568d84c
- What C# does: takes the nearest edge of the area, which can be the one behind the goal
  line.
- What Rust does: treats the area as reaching past the wall.
- Test: `soccer::know::receive::tests::leaves_the_penalty_area_in_front_of_the_goal`
- Parity: such robots stand in front of or beside the area.

### A shot aims at the gap, not at the goal centre
- Kind: bug
- TyrSharp: `Soccer/Knowledge/Knowledge.AttackerDecision.cs:220` at 568d84c
- What C# does: finds the widest gap in the goal, uses only its width, and always aims at
  the goal centre, also when the goalkeeper stands there. C++ aims at the middle of the gap
  when it is wider than 1 degree (`source/soccer/plays/normal_play_att.cpp`).
- What Rust does: aims where the smoothed middle of the gap crosses the goal line, at least
  a ball radius inside the posts. With a gap of 1 degree or less, at the goal centre.
- Test: `soccer::know::attack::tests::a_blocker_in_front_of_the_goal_centre_is_shot_past`,
  `soccer::know::attack::tests::a_shot_aims_at_the_middle_of_the_gap`
- Parity: every shot at a partly covered goal has another direction.

### The attacker holds its choice between passing and shooting
- Kind: bug
- TyrSharp: `Soccer/Knowledge/Knowledge.AttackerDecision.cs:99` and `:105` at 568d84c
- What C# does: the counter jumps to 1 or -1 as soon as the preference changes, and only
  its sign is read, so the hysteresis holds nothing. C++ counts down through zero.
- What Rust does: changes only after the other choice has looked better for 480 ms without
  a break. Without a receiver it shoots at once.
- Test: `soccer::know::attack::tests::a_choice_is_held_for_a_time_and_not_for_a_number_of_ticks`
- Parity: the attacker no longer flickers between two aims.

### A new attacker decides by its role from the first tick
- Kind: bug
- TyrSharp: `Soccer/Knowledge/Knowledge.AttackerDecision.cs:32` at 568d84c
- What C# does: decisions are made for last tick's attacker. A robot that has just become
  attacker gets a default for one tick: full power at the goal centre.
- What Rust does: every robot has its options each tick, and this tick's role picks.
- Test: `soccer::know::attack::tests::clearing_chips_over_a_blocker_and_shoots_without_one`
- Parity: the first tick after a change of attacker.


### A ball that has passed, or flies overhead, is no imminent impact
- Kind: bug
- TyrSharp: `Soccer/Skills/InterceptV2.cs:220` and `:236` at 568d84c
- What C# does: measures an unsigned distance to the closest point of an infinite line, so
  a ball rolling away counts as arriving, and ignores the ball's height.
- What Rust does: the kicker must be ahead of the ball on its real path, and a hop above
  120 mm does not count before its touchdown.
- Test: `soccer::skills::receive::tests::a_ball_that_is_past_is_no_impact`,
  `soccer::skills::receive::tests::a_ball_overhead_is_no_impact`
- Parity: the attacker no longer waits behind a ball that got away.

### A waiting receiver ignores a ball that rolls away
- Kind: bug
- TyrSharp: `Soccer/Skills/WaitForBall.cs:22` at 568d84c
- What C# does: any ball above 100 mm/s, in any direction, pulls the robot from its position
  onto the ball's line.
- What Rust does: only a ball coming towards the robot does.
- Test: `soccer::skills::receive::tests::waits_until_the_ball_comes`
- Parity: the second ball placer keeps its place while the first adjusts the ball.

### One-touch at a target ignored the incoming ball
- Kind: bug
- TyrSharp: `Soccer/Skills/OneTouch.cs:27`, `Soccer/Tactics/Attacker.cs:197-199` at 568d84c
- What C# does: with a target point, which is how the attacker always calls it, the robot
  faces the target; the redirect model in the same file is used only without one. The ball
  keeps part of its sideways speed and misses: over 10 degrees for a 3 m/s crossing ball
  and a 6 m/s kick, by C#'s own model.
- What Rust does: uses the redirect model in both cases and solves for the facing by
  bisection. For a shot the tactic gives no target, and the skill finds the gap.
- Test: `soccer::skills::kick::tests::a_one_touch_at_a_target_sends_the_ball_there_and_waits_at_rest`,
  `soccer::skills::kick::tests::a_redirected_ball_goes_to_the_target`,
  `soccer::tactics::attacker::tests::a_one_touch_shot_leaves_the_aim_to_the_skill`
- Parity: one-touches face up to 10 to 20 degrees more towards the incoming ball.

### One-touch met the ball off the kicker's middle
- Kind: bug
- TyrSharp: `Soccer/Skills/OneTouch.cs:25` at 568d84c
- What C# does: puts a point 78 mm ahead of the robot's centre on the ball's path, measured
  towards the target and not along the facing. A ball at rest is given a path along +x.
- What Rust does: uses the front plus the ball radius along the facing. A ball at rest is
  met where it is.
- Test: `soccer::skills::kick::tests::a_one_touch_meets_the_ball_with_the_middle_of_the_kicker`
- Parity: the robot stands about 18 mm further back, and a few centimetres sideways for
  oblique balls.

### Turning with the ball jumped sideways when aligned
- Kind: bug
- TyrSharp: `Soccer/Skills/DribbleToDirection.cs:50` at 568d84c
- What C# does: stands 45 mm to the outside of the turn, chosen by the sign of the remaining
  angle. Once aligned the target flips by 90 mm with noise.
- What Rust does: the offset fades out over the last 8 degrees.
- Test: `soccer::skills::kick::tests::turning_with_the_ball_ends_behind_it_without_a_jump`
- Parity: only below 8 degrees.

### The wall stood behind the ball when the kicker was on our side of it
- Kind: bug
- TyrSharp: `Soccer/Skills/DefenceWall.cs:35` at 568d84c
- What C# does: always stands on the far side of the ball from the nearest opponent. While
  that opponent walks round the ball, the wall is sent away from our goal.
- What Rust does: mirrors the direction back to our goal's side beyond 90 degrees, without a
  jump, and stays on the field and out of our penalty area.
- Test: `soccer::skills::defend::tests::the_wall_is_far_enough_and_on_our_side_of_the_ball`
- Parity: the same place when the kicker is behind the ball.

### The kickoff wall could be sent into the opponent's half
- Kind: bug
- TyrSharp: `Soccer/Skills/DefenceWall.cs:21` at 568d84c
- What C# does: `Kickoff` only changes an angle that nothing reads.
- What Rust does: the target is at least a robot radius inside our half.
- Test: `soccer::skills::defend::tests::at_the_kickoff_the_wall_stays_in_our_half`
- Parity: only when their kicker stands beside the ball or on our side of it.

### A marker could be sent past the ball
- Kind: bug
- TyrSharp: `Soccer/Skills/MarkToBall.cs:19` at 568d84c
- What C# does: goes the full distance from the opponent, also when the ball is nearer.
- What Rust does: never goes past the ball (or the goal).
- Test: `soccer::skills::defend::tests::a_marker_does_not_stand_behind_the_ball`
- Parity: only with an opponent within 220 mm of the ball.


### Circling: the approach was too fast to stop at the ball
- Kind: bug
- TyrSharp: `Soccer/Tactics/CircleBall.cs:103` at 568d84c
- What C# does: drives at the ball's centre with the normal profile, then at 600 mm switches
  to a profile that brakes more softly. Up to 2.2 m/s there needs 1 m to stop with 0.46 m
  left, so the robot runs into the ball. The C++ approached at 900 mm/s.
- What Rust does: aims short of the ball, so that the calm profile can still stop the robot
  at the circle.
- Test: `soccer::tactics::circle_ball::tests::the_robot_gets_behind_the_ball_without_touching_it_and_kicks`
- Parity: slower over the last metre.

### Circling: a kick that was called off pushed the ball
- Kind: bug
- TyrSharp: `Soccer/Tactics/CircleBall.cs:71` at 568d84c
- What C# does: stays in the kick state when the power drops to zero, and drives into the
  ball without kicking.
- What Rust does: goes back to waiting behind the ball.
- Test: `soccer::tactics::circle_ball::tests::a_kick_that_is_called_off_does_not_touch_the_ball`
- Parity: only when the kick is withdrawn at the last moment.

### One-touch feasibility is judged at the robot
- Kind: bug
- TyrSharp: `Soccer/Tactics/Attacker.cs:192-193` at 568d84c
- What C# does: compares where the ball comes from with the direction from the ball to the
  target, which is not the angle the ball turns by while it is far from the robot.
- What Rust does: uses the direction from the robot to the target, as C++ does for shots.
- Test: `soccer::tactics::attacker::tests::the_one_touch_angle_is_the_one_at_the_robot`
- Parity: some balls that were stopped are redirected, and the other way round.

### A ball that stopped short is not waited for
- Kind: bug
- TyrSharp: `Soccer/Tactics/Attacker.cs:124-131` and `:205` at 568d84c
- What C# does: any velocity above zero with a part towards the robot counts as "coming",
  so noise on a resting ball keeps the robot waiting.
- What Rust does: a ball at 100 mm/s or less does not come.
- Test: `soccer::tactics::attacker::tests::a_ball_that_stops_short_is_not_waited_for`
- Parity: no more standing on the wrong side of a dead ball.

### The interception keeps its plan
- Kind: bug
- TyrSharp: `Soccer/Tactics/Attacker.cs:175` at 568d84c
- What C# does: creates a new `InterceptV2` every tick, so its previous plan and the 150 ms
  plan hysteresis are always lost.
- What Rust does: the tactic keeps the skill's memory as long as it intercepts.
- Test: `soccer::tactics::attacker::tests::an_interception_remembers_its_plan`,
  `soccer::know::intercept::tests::keeps_to_the_previous_plan_when_another_is_barely_better`
- Parity: the robot wavers less between meeting points.

### The keeper no longer steps past a ball close to the goal
- Kind: bug
- TyrSharp: `Soccer/Tactics/Goalie.cs:95` and `:106` at 568d84c
- What C# does: computes `ballPositionEffect` and never uses it; the C++ limited the keeper's
  rectangle with it. For a ball between about 450 and 900 mm in front of the goal, the
  target is on the far side of the ball.
- What Rust does: the distance from the goal is at most the ball's distance minus a robot
  radius and a ball radius.
- Test: `soccer::tactics::goalie::tests::never_steps_past_a_ball_close_to_the_goal`
- Parity: only with the ball closer than about 1 m.

### The keeper stays on its line until their penalty is in play
- Kind: bug
- TyrSharp: `Soccer/Tactics/Goalie.cs:61` at 568d84c
- What C# does: plays its normal tactic during the whole penalty, so it stands up to 900 mm
  out before the kick. The C++ held it on the line during prepare.
- What Rust does: before the ball is in play the target is on the goal line between the
  posts, without dive or clear.
- Test: `soccer::tactics::goalie::tests::stays_on_the_goal_line_until_their_penalty_is_in_play`
- Parity: the keeper's place before their penalty kick.

### A shot interrupts a clearance at once
- Kind: bug
- TyrSharp: `Soccer/Tactics/Goalie.cs:58` at 568d84c
- What C# does: `Clear` can only go to `Normal`, 300 ms after the ball stops asking for it.
  A shot in that time is not dived for.
- What Rust does: goes from clearing to diving in the same tick.
- Test: `soccer::tactics::goalie::tests::a_shot_ends_a_clearance_at_once`
- Parity: up to 300 ms earlier dive after a clearance.

### Dive and clear end when the game stops, and stay in the area
- Kind: bug
- TyrSharp: `Soccer/Tactics/Goalie.cs:55`, `:58` and `:207` at 568d84c
- What C# does: keeps diving for 100 ms or clearing for 300 ms after the referee stops
  play; in the 100 ms after a deflected shot it drives to the closest point on the ball's
  line, which can be outside our area.
- What Rust does: blocks as soon as diving is not allowed, and clamps every dive target
  into our penalty area.
- Test: `soccer::tactics::goalie::tests::holds_a_dive_for_a_moment_but_not_past_a_stop`
- Parity: at most 300 ms after a stop; after a deflection.

### A lone defender left the shot to a partner that was not there
- Kind: bug
- TyrSharp: `Soccer/Tactics/Defender.cs:160-169` at 568d84c
- What C# does: a defender without a partner compares itself with the place where the other
  one would stand. When that place is closer to the ball's path, the absent defender
  "dives" and the real one moves beside the path, out of the way. It also stands at its own
  side's place, which leaves the other half of the goal open.
- What Rust does: only a defender that a robot plays can dive, and one alone stands between
  the two places of a pair.
- Test: `soccer::tactics::defender::tests::a_lone_defender_blocks_the_shot_itself`,
  `soccer::tactics::defender::tests::a_lone_defender_stands_in_the_middle_whichever_slot_it_has`
- Parity: only with one defender, which happens with three robots or fewer.

### Defenders do not cross or overlap in front of a close ball
- Kind: bug
- TyrSharp: `Soccer/Tactics/Defender.cs:149` at 568d84c
- What C# does: moves each defender a full radius towards the middle even when the middle
  is closer. With the ball just outside our area the two swap sides and their targets are
  about 80 mm apart. The shift also has a part towards the goal, so for balls from the side
  the target is less than a radius from our area.
- What Rust does: shifts the shot line by a radius and takes the place where it meets the
  edge of the area, and keeps at least 200 mm between the two centres.
- Test: `soccer::tactics::defender::tests::they_do_not_cross_in_front_of_a_close_ball`,
  `soccer::tactics::defender::tests::a_pair_stands_outside_the_area_side_by_side`
- Parity: balls close to our area; far balls give the same cover within a robot radius.

### Defenders dive only in open play
- Kind: bug
- TyrSharp: `Soccer/Tactics/Defender.cs:47` at 568d84c
- What C# does: dives with the chip armed whenever the ball rolls at our goal, also in Stop
  and while we place the ball ourselves. The C++ required a running game.
- What Rust does: dives only in `Running`.
- Test: `soccer::tactics::defender::tests::nobody_dives_into_a_ball_we_place`
- Parity: none in open play.

### A lunge meets the ball before our area
- Kind: bug
- TyrSharp: `Soccer/Tactics/Defender.cs:164` at 568d84c
- What C# does: goes for the closest point on the ball's line, also when that is inside our
  area; navigation then picks some nearby free point off the line.
- What Rust does: meets the ball where its path enters the closed area.
- Test: `soccer::tactics::defender::tests::a_dive_never_leads_into_the_area`
- Parity: slanted shots close to our area.

### The second defender has a place when it is on the ball's path
- Kind: bug
- TyrSharp: `Soccer/Tactics/Defender.cs:195` and `:214` at 568d84c
- What C# does: normalises a zero vector when the partner stands on the ball's line, which
  gives a NaN target.
- What Rust does: picks the partner's own side.
- Test: `soccer::tactics::defender::tests::a_partner_on_the_ball_path_still_gets_a_place`
- Parity: none otherwise.

### The penalty taker kicks towards the goal
- Kind: bug
- TyrSharp: `Soccer/Tactics/PenaltyUsShootout.cs:72` at 568d84c
- What C# does: while moving forward it passes the direction from the goal to the ball to
  `KickBall`, which takes the kick direction, so it kicks away from the goal. The value was
  right in the C++, whose skill had the opposite convention.
- What Rust does: kicks from the ball towards the goal.
- Test: `soccer::tactics::penalty_kick::tests::every_kick_goes_towards_the_goal`
- Parity: the penalty advances instead of going back.

### The penalty taker waits without touching the ball
- Kind: bug
- TyrSharp: `Soccer/Tactics/PenaltyUsShootout.cs:53` at 568d84c
- What C# does: before the start signal it runs `CircleKick`, which drives to the ball's
  own position and pushes the ball.
- What Rust does: waits 160 mm behind the ball and drives round it.
- Test: `soccer::tactics::penalty_kick::tests::waits_behind_the_ball_without_touching_it`
- Parity: the place during prepare.

### The carry turned around at the target
- Kind: bug
- TyrSharp: `Soccer/Tactics/BallPlacement.cs:301` at 568d84c
- What C# does: takes the carry axis from the target to the middle between the robots. At
  the target that vector is noise or zero, so the robots swap sides or get NaN targets.
- What Rust does: uses the line between the two robots.
- Test: `soccer::tactics::placement::tests::the_carry_ends_with_the_ball_on_the_target`
- Parity: the same path until the end.

### Retreat was measured from the target, not the ball, and could lead into a wall
- Kind: bug
- TyrSharp: `Soccer/Tactics/BallPlacement.cs:129` at 568d84c
- What C# does: backs off 600/800 mm from the target. With the ball up to 100 mm off, a
  robot's edge can be 410 mm from the ball where the rules ask for 500. It retreats along
  the current ray even when that point is beyond the wall; the robot stops short and the
  state never ends.
- What Rust does: measures from the ball, and turns the direction in 15 degree steps until
  a robot fits there.
- Test: `soccer::tactics::placement::tests::placers_leave_a_placed_ball_alone_and_get_clear`,
  `soccer::tactics::placement::tests::placers_find_room_to_retreat_next_to_a_wall`
- Parity: end positions shift by the placement error; near walls.

### The wall kick always used the same side
- Kind: bug
- TyrSharp: `Soccer/Tactics/BallPlacement.cs:343` and `:172` at 568d84c
- What C# does: the kicker always stands at +60 degrees from the wall's normal, which in
  half of the corners is inside a wall. The back of the goal is taken to be at the boundary
  wall, and the normal is ball minus wall point, which points outwards for a ball measured
  slightly inside the wall.
- What Rust does: takes the side where a robot fits, and of two the one from which the ball
  bounces towards the target; uses the goal's depth; outer walls always push towards the
  field.
- Test: `soccer::tactics::placement::tests::the_wall_kicker_stands_where_a_robot_fits`,
  `soccer::tactics::placement::tests::a_ball_seen_inside_a_wall_is_kicked_from_the_field`
- Parity: the side differs in about half of the cases.

### A stuck ball: no state cycling, and a pass cannot wait forever
- Kind: bug
- TyrSharp: `Soccer/Tactics/BallPlacement.cs:263` and `:95` at 568d84c
- What C# does: with no room for the line-up, cycles Idle, KissInit, Stuck up to 10 times
  per tick until a flag happens to be set. The long-distance pass ends only with the ball
  within 1 m of the target; without room behind the ball it waits forever.
- What Rust does: decides once whether the carry or the pass is possible, stays with the
  wall kick until the ball has moved 50 mm, and checks for room before and during the pass.
- Test: `soccer::tactics::placement::tests::without_room_behind_the_ball_the_robots_settle_on_the_wall_kick`,
  `soccer::tactics::placement::tests::a_pass_that_ends_at_a_wall_does_not_wait_forever`
- Parity: only near walls.

### A hidden ball counted as lost
- Kind: bug
- TyrSharp: `Soccer/Tactics/BallPlacement.cs:142` at 568d84c
- What C# does: aborts the carry when the ball is 150 mm from the line between the robots,
  even when they hide it and its position is old. The C++ checked that the ball was seen.
- What Rust does: aborts only if the ball was seen within 150 ms.
- Test: `soccer::tactics::placement::tests::a_hidden_ball_is_not_a_lost_one`
- Parity: fewer aborted carries.

### The ball was released while still rolling
- Kind: bug
- TyrSharp: `Soccer/Tactics/BallPlacement.cs:80` at 568d84c
- What C# does: releases 333 ms after the middle between the robots is within 100 mm of the
  target, while the rear robot may still be pushing.
- What Rust does: also needs the ball at rest.
- Test: `soccer::tactics::placement::tests::a_ball_that_still_rolls_is_not_released`
- Parity: the release can come some tenths of a second later.

### The ball was carried through a goal
- Kind: bug
- TyrSharp: `Soccer/Tactics/BallPlacement.cs:71` at 568d84c
- What C# does: checks the line-up only against the outer walls, then carries with no
  obstacles, through a goal if need be.
- What Rust does: the line-up, the carry and the pass must be clear of the goal walls;
  otherwise the ball is kicked away first.
- Test: `soccer::tactics::placement::tests::the_ball_is_not_carried_through_a_goal`
- Parity: only behind the goal lines.

### A placement pass fell short
- Kind: bug
- TyrSharp: `Soccer/Tactics/BallPlacement.cs:388-389` at 568d84c
- What C# does: passes with a fixed 2000, which by the ball model rolls about 3.8 m. Passes
  are used above 4 m, so every one stops short and is finished by a second pass or a carry.
- What Rust does: kicks with the speed that would roll the ball 800 mm past the target
  (`tactics.placement.pass_beyond`), found from the ball model, up to
  `tactics.placement.pass_speed` (5000 mm/s).
- Test: `soccer::tactics::placement::tests::a_pass_is_kicked_hard_enough_to_arrive`
- Parity: placement passes are faster the longer they are.

### Supporters attacked during their ball placement in our half
- Kind: bug
- TyrSharp: `Soccer/Plays/TheirBallPlacement.cs:24-34` at 568d84c
- What C# does: sends every spare robot to an attacking zone wherever the ball is. The
  placement often ends with a free kick of the other team, and with the ball in our half they
  are then out of place. C++ picked the zones by whether we defend
  (`source/soccer/plays/their_place_ball.cpp`).
- What Rust does: with the ball in our half the supporters take the zones that defend best,
  as in C++.
- Test: `soccer::plays::tests::supporters_defend_their_ball_placement_in_our_half`
- Parity: only for their placements in our half.

### We attacked while they were still taking their restart
- Kind: bug
- TyrSharp: `Soccer/Knowledge/Knowledge.Defense.cs:81-97` at 568d84c
- What C# does: only the ball's place decides whether we defend. After their free kick in the
  other half, and after a kickoff that finds us not defending, the team attacks the moment
  the ball is in play, although the other team has it. C++ stayed in defence for 2 s
  (`source/soccer/helpers/calc_is_defending.cpp`).
- What Rust does: stays in defence for `know.defense.after_their_restart`, 2 s by default,
  from when their kickoff or free kick becomes open play.
- Test: `soccer::know::defense::tests::after_their_restart_we_stay_in_defence_for_a_while`
- Parity: only in those 2 s.

### The attacker did not challenge an opponent at the ball
- Kind: bug
- TyrSharp: `Soccer/Tactics/Attacker.cs:43-47` and `:83-91` at 568d84c
- What C# does: plans an interception for a ball that rolls, until it is slower than
  100 mm/s. The path of a ball that an opponent dribbles or is about to kick says nothing
  about where it will be. C++ went straight for it with an opponent within 500 mm of the ball
  (`source/soccer/tactics/attacker.cpp`, `findKickerOpp`).
- What Rust does: goes for the ball when an opponent within 500 mm has it, which means that
  the ball is no faster than 1 m/s relative to that opponent. C++ looked at the distance
  alone, so a pass of ours that rolled by an opponent could be missed. The robot
  goes on until the opponent is 600 mm from the ball or the ball 1.5 m/s faster; C++ changed
  between the two states every tick while the ball rolled.
- Test: `soccer::tactics::attacker::tests::an_opponent_that_has_the_ball_is_challenged`,
  `soccer::tactics::attacker::tests::a_pass_past_an_opponent_is_still_received`
- Parity: only with an opponent that close to a rolling ball.

### The receiver of a placement pass was replaced again and again
- Kind: bug
- TyrSharp: `Soccer/Role/BallPlacer.cs:20-41` at 568d84c
- What C# does: judges who should be the placer on the target's side by the way to the ball,
  also while that placer is sent to the target to receive a pass. The closer it comes to the
  target, the worse it looks, until another robot takes over and starts from the ball again.
  In the simulator 7 of 100 placements were not done in time.
- What Rust does: judges it by the way to the target while the ball is passed. All 100 are
  done.
- Test: `soccer::tactics::placement::tests::the_receiver_of_a_pass_is_judged_by_the_way_to_the_target`,
  `soccer/tests/game.rs::the_receiver_of_a_placement_pass_is_not_replaced`
- Parity: only for a placement with a pass.

### The robots pushed the ball before our own kickoff or free kick
- Kind: bug
- TyrSharp: `Soccer/Tactics/CircleBall.cs:167`, `Soccer/Robot/Robot.Obstacles.cs:73-83` at 568d84c
- What C# does: the kicker goes round the ball with the normal profile, 140 mm from its
  centre. A real robot follows its orders late, and at 0.6 m/s that takes it 40 mm into the
  circle and against the ball. All its team mates may drive through the ball and through the
  kicker's way round it, because the rules let the team near the ball. In the simulator the
  ball was touched before the kick in 14 of 200 free kicks, and before the whistle in 16 of
  160 kickoffs after a change of ends. In part that was navigation's (see `nav.md`, "Robots
  touched the ball on their way out of its keep-out").
- What Rust does: goes round the ball with the slow profile, and every other robot stays
  230 mm away from the ball until it is in play, at a kickoff 500 mm. None of the 200 free kicks has such a touch
  any more. At our ball placement the robots that do not place the ball stay away from
  it too, and from its way to the target.
- Test: `soccer::tactics::circle_ball::tests::the_robot_goes_round_no_faster_than_it_can_hold_the_circle`,
  `soccer/tests/game.rs::the_others_leave_room_at_the_ball`,
  `tyr/tests/rules.rs::nobody_touches_the_ball_before_the_kickoff`
- Parity: it takes up to a second longer to get behind the ball.

### The game controller never went on from our kickoff
- Kind: bug
- TyrSharp: `Soccer/Plays/OurKickoff.cs:20-26`, `Soccer/Tactics/CircleBall.cs` at 568d84c
- What C# does: the kicker waits for the whistle in its place behind the ball. The kick goes to
  the wing, so that place is on the halfway line. The rules allow it: the kicker may be in the
  whole centre circle. But the game controller goes on by itself only after it has seen every
  robot in its own half for 2 s, and makes no exception for the kicker (`readyToContinueKickoff`
  in `process_continue_next_command.go` of ssl-game-controller at d267f6b). A person has to give
  the normal start.
- What Rust does: until the whistle the kicker waits 300 mm off the ball on the side it will
  kick from, moved back into our half.
- Test: `soccer/tests/game.rs::at_a_kickoff_everyone_stays_in_our_half`,
  `tyr/tests/rules.rs::a_kickoff`
- Parity: the kick comes about 1 s after the whistle, and 0.2 s before.

### A restart was kicked before the robot faced the target
- Kind: bug
- TyrSharp: `Soccer/Tactics/CircleBall.cs:62-69`, `Soccer/Skills/CircleKick.cs:14-17` at 568d84c
- What C# does: kicks as soon as the robot is in its place behind the ball. The ball leaves in
  the direction the robot faces, and that can still be tens of degrees off when the target has
  just changed.
- What Rust does: also waits until the robot faces the target to within
  `tactics.circle_ball.kick_angle`. After a second in its place it takes a poorer heading, up
  to 16 degrees off, so that a robot that cannot hold its heading still kicks. On the way in it
  gives the kick up when it is turned away by more than twice what it may at the start. It
  turns to the target from 30 degrees before its place on, instead of facing the ball until the
  kick. The kick is no longer given up by the angle round the ball but by how far
  the robot is to the side of the line, 35 mm: next to the ball the cameras' noise alone is a
  big angle.
- Test: `soccer::tactics::circle_ball::tests::the_robot_faces_the_target_before_it_drives_in`,
  `soccer::tactics::circle_ball::tests::a_robot_that_is_always_a_little_off_still_kicks`
- Parity: the kick comes later when the robot still has to turn.

### Robots dribbled further than the rules allow
- Kind: bug
- TyrSharp: `Soccer/Tactics/Attacker.cs` at 568d84c (nothing there looks at it)
- What C# does: nothing limits how far a robot takes the ball. The rules allow 1 m. In the
  simulator a robot that turned with the ball while it chased it took it for up to 2.5 m, about
  once in 60 games.
- What Rust does: in open play a robot that has had the ball at its hull for 600 mm backs off
  and stops its dribbler, whatever its role, and the ball rolls away from it. One that does
  not get away from the ball within a second goes on with what it does.
- Test: `soccer/tests/game.rs::nobody_dribbles_further_than_the_rules_allow`,
  `soccer/tests/game.rs::a_robot_that_let_the_ball_go_is_not_stuck_at_it`
- Parity: only for a robot that keeps the ball that long.

## Open questions

Kept as in TyrSharp, for the team to decide. None blocks the port.

- **Chip distances.** A pass chip of power 35 lands at 312 mm by the simulator's rule and
  peaks at about 78 mm, which clears no robot. Either the power means something else on the
  real robot or the three chip values need tuning (`know.attack`, goalie, free kick). At
  the other end, a clearance of power 150 is 5734 mm, which needs 7.5 m/s; the league
  allows 6.5 m/s, so the shell's limit shortens it.
- **Our kickoff with few robots.** The kick goes to the first receiver's place on the
  wing, also when there are too few robots for anyone to wait there.
- **Prediction with several cameras.** `Input::world_arrival` is when the last frame of any
  camera arrived. If that is an older frame than the one the world's time is from, the
  prediction is short by the time between the two arrivals, less than a tick. The arrival of
  the frame that gave the world its time would remove it.
- **A restart with an opponent at the ball.** The kicker circles at 244 mm and waits for
  room. An opponent that stands there (against the rules) blocks it until the referee acts.
- **Two margins to our penalty area.** `know.receive.penalty_area_margin` is 110 mm and
  `skills.defend.penalty_area_margin` 100 mm, as the two C# settings they come from.
- **`PenaltyAreaMark`.** On, as in `config.toml`, every goal-side marker stands at the edge
  of our area on the opponent-to-goal line and the marking distance is ignored.
  `skills.defend.mark_at_penalty_area = false` gives "at the distance, moved to the edge if
  inside".
- **One-touch model values** (friction 0.4, bounce 0.14) were never exercised by the
  attacker in C# and matter now.
- **`dribble_to`** ends 110 mm behind the ball with the dribbler off, as in C# and C++, so
  it never pushes the ball. Only manual control uses it.
- **Zone points.** Only a zone's centre is ever considered (C++ has a TODO to search the
  zone), and the one-touch score that was meant to count is cancelled by a `max`.
- **Crowded zones.** A zone with more than two of our robots scores 0; C# counts everyone,
  C++ counted only the attacker and the defenders.
- **Halfway hysteresis.** C# uses 500 mm each way; C++ starts defending 300 mm inside the
  opponent half and stops at 800 mm.
- **Chips at our goal** count as shots whatever their height.
- **Slow shots.** A ball in our area that needs more than 3 s to the line is neither dived
  for nor cleared until 3 s remain.
- **Keeper.** `box_notch` 900 leaves a division B keeper a box of 100 by 200 mm. On the
  line for their penalty its centre is on the goal line (C++: 85 mm in front). In Stop it
  keeps 550 mm from the ball also inside our area. It clears balls up to 200 mm outside
  our area. The shared early bonus now pulls it towards the shooter; it may need its own
  value.
- **Penalty.** The taker has no fallback if the ball never gets within 5500 mm of the goal
  before the time runs out.
- **Clearing and passing.** C# chips when an opponent is anywhere on the way (their keeper
  is enough); C++ looked within 200 mm (clear) and 2 m (pass). Two equally good receivers
  can alternate from tick to tick.
- **Placement.** Both robots start the carry together, so the ball rolls loose in front of
  the rear one until the target. A failing wall kick is not retried from further back (C++
  did). With one placer only, the line-up waits forever. Whether the carry works with real
  dribblers and a real ball is not tested here: the test simulator has no contact.
- **Interception** searches up to the walls although play stops at the lines;
  `wait_for_ball` follows the ball's infinite line however far away; a robot behind a ball
  faster than 300 mm/s keeps the full ball keep-out while chasing.
- **Timeout** has no play, as in C#: the robots halt.
