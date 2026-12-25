# referee

TyrSharp paths are at commit 568d84c. The league rules are the edition of 2026-09-19, the game
controller is ssl-game-controller at its master of 2026-12-25. "Run" means the C# `Referee.Process`
was driven by a scratch test with vision frames every 10 ms and game controller packets every
25 ms, over every phase between the two.

Three entries about the referee state are in [base-msg.md](base-msg.md), because the message type
rules them out: the time of a state, stale data between transitions, and a missing countdown. Two
are in [io.md](io.md): a missing placement position and an unknown side.

## Bugs

### A kick is not noticed by the ball
- Kind: bug
- TyrSharp: `Referee/Referee.cs:65` and `:88` at 568d84c
- What C# does: the ball counts as moved after five calls of `Process` that see it 50 mm away.
  The count starts again in every call that brings a packet with a changed countdown, which is
  every packet of the game controller while a kick may be taken. Between two packets there are at
  most four calls. Run: a free kick whose ball moved after 1 s became `Running` after exactly
  5000 ms, when the countdown reached 0, in all 500 phases; a kickoff after 10 000 ms. Until then
  we keep 0.5 m from a ball the opponent has long played. With 1 % of the packets lost it was
  noticed in 157 of 200 runs, because a lost packet leaves room for five calls, so on a real
  network it looks intermittent. The count never goes down either: one outlier every 20 frames
  adds up to a kick, and one moved frame seen in five calls is enough.
- What Rust does: the ball has to be seen `ball_moved_distance` away for `ball_moved_hold`
  (50 ms) without a sighting nearer in between. The time is that of the sightings, so a ball
  that vision has lost and keeps at the place of one bad frame is not a kick. Packets do not
  touch any of it.
- Test: `referee` test `rules::the_hold_is_time_and_packets_do_not_restart_it`,
  `rules::the_ball_has_to_stay_away`, `rules::a_lost_ball_is_not_a_kicked_ball`
- Parity: every kickoff and free kick ends earlier than in C#, when the ball moves.

### A penalty turns into normal play
- Kind: bug
- TyrSharp: `Common/Referee/Data/State.cs:15`, `Referee/Referee.cs:41` and `:80` at 568d84c
- What C# does: a penalty counts as a restart, so it becomes `Running` once the ball has moved or
  the countdown is at 0, and every robot joins in. `Tests/Referee/RefereeTests.cs:222` expects it,
  so it was meant. The rules (5.3.5) keep every robot but the kicker and the keeper 1 m behind the
  ball "throughout the procedure", and the game controller keeps its state at penalty until it
  sends the stop. C++ Tyr had a state of its own for it (`PenaltyInPlay`). Run: `Running` 41 to
  50 ms after the ball moved with packets every 100 ms, and after 10 000 ms by the countdown.
- What Rust does: a penalty until the next command. Its phase goes from `Ready` to `InPlay` when
  the ball has moved, which is when the keeper may leave its line. Time running out changes
  nothing: the game controller stops a penalty that takes too long.
- Test: `referee` test `rules::a_penalty_ends_with_the_next_command`,
  `rules::the_ball_of_a_penalty_is_in_play_when_it_has_moved`,
  `rules::time_does_not_put_the_ball_of_a_penalty_in_play`,
  `invariants::only_a_kick_ends_without_a_command`
- Parity: the state after the kick of a penalty.

### A kickoff measures the ball from the prepare command
- Kind: bug
- TyrSharp: `Referee/Referee.cs:60` at 568d84c
- What C# does: remembers where the ball lies when the game state changes. The normal start
  changes `Ready` only, so a ball that moved 50 mm during the preparation counts as kicked at the
  normal start. Run: `Running` 41 to 50 ms after the normal start with nobody near the ball
  (packets every 100 ms; at 25 ms the bug above hides it). C++ Tyr measured from the normal start.
- What Rust does: measures from where the ball is when the kick is allowed.
- Test: `referee` test `rules::a_kickoff_measures_from_the_normal_start`
- Parity: kickoffs and penalties whose ball moved during the preparation.

### The ball's place can be one it never had
- Kind: bug
- TyrSharp: `Referee/Referee.cs:60` and `:85` at 568d84c
- What C# does: two kicks given without a stop between them share the place of the first. A
  command that comes before the first vision frame measures from (0, 0). Run: in both cases a ball
  that lay still was "kicked" after five frames. A ball that vision has lost is measured from
  where it was last seen (read, not run), so one that a robot covered while it was placed is
  "kicked" when it shows up.
- What Rust does: every command that allows a kick measures from where the ball is first seen
  after it. The cost is a kick that is taken while the ball is hidden and stops within 50 mm of
  where it shows up; the countdown ends that one.
- Test: `referee` test `rules::every_kick_measures_from_where_the_ball_is_then`,
  `rules::a_ball_first_seen_during_the_kick_is_the_reference`,
  `rules::a_kick_is_measured_between_places_the_ball_was_seen_at`
- Parity: none while the ball is seen.

### A normal start without a prepare command is ignored
- Kind: bug
- TyrSharp: `Referee/Referee.cs:116` at 568d84c
- What C# does: logs a warning and keeps the state. Started in the middle of a game it stays at
  `None`, for which no play exists, until the next command (run: 25 s of packets). After a gap in
  the network it plays the stop play through the whole action.
- What Rust does: a normal start starts a kickoff or a penalty (rules 5.3.1), and here we do not
  know which or for whom. When its countdown is over, the game is `Running`. While it is not, the
  state is `Stop`, which keeps us off the ball, until the ball moves or the countdown ends
  (`kick_timeout` when there is no countdown). In the shootout stage it is a penalty, so `Stop`
  until the next command. A penalty in normal time that we missed the preparation of does become
  `Running` when its ball moves. A game controller that is started again during a kickoff or a
  penalty is heard the same way: `Stop` is wrong for the team that kicks, and keeps us off the
  ball until it moves.
- Test: `referee` test `rules::a_normal_start_out_of_nowhere_waits_for_its_kick`
- Parity: none in a match heard from its start.

### A command is known by its counter alone
- Kind: bug
- TyrSharp: `Referee/Referee.cs:35` at 568d84c
- What C# does: a packet is a new command when its counter differs from the last one. The game
  controller raises the counter for a command it gives, and not when the operator takes a command
  back or resets the match: then its packets say halt under the counter and time of the command
  before (`internal/app/engine`: revert and `ResetMatch`), and the robots play on. A game
  controller that is started again can also be at the counter we saw last. Run: STOP with
  counter 1, then HALT with counter 1: the state stays `Stop`.
- What Rust does: a packet is a new command when its counter, the time of its command, or the
  command itself differs.
- Test: `referee` test `rules::a_halt_under_an_old_counter_is_heard`,
  `rules::a_restarted_game_controller_is_heard`
- Parity: none.

### Ball placement without a place
- Kind: bug
- TyrSharp: `Soccer/Tactics/BallPlacement.cs:82` at 568d84c
- What C# does: the missing position reads as (0, 0) (see io.md), and the ball is brought to the
  centre of the field, or the way there is kept free for the opponent.
- What Rust does: the state is `Stop`, with a warning. `BallPlacement` always has its target.
- Test: `referee` test `rules::ball_placement_without_a_place_is_a_stop`
- Parity: none for packets that have the position.

### An indirect free kick ends the referee thread
- Kind: bug
- TyrSharp: `Referee/Referee.cs:150`, `Referee/StateExtensions.cs:35` at 568d84c
- What C# does: throws on the two indirect free kick commands, on every call. Nothing catches it.
  Only old game logs have them.
- What Rust does: `io` reads them as free kicks.
- Test: `io::convert::referee::tests::every_command_and_stage`
- Parity: none.

## Design

### A silent game controller is no referee
- Kind: design
- What C# does: keeps the last state for ever.
- What Rust does: after `silence_timeout` (500 ms, twenty packets) the state is `Lost`, which is
  acted on as a halt: we would not hear a stop. `Unknown` is only for the time before the first
  packet. The state from before is kept and comes back when the game controller is heard again
  with the same command, so a gap does not lose a penalty or give a free kick twice. The ball is
  watched through the gap.
- Test: `referee` test `rules::a_silent_game_controller_is_no_referee`,
  `rules::a_gap_loses_nothing_when_the_command_is_the_same_after_it`,
  `rules::the_ball_is_watched_through_a_gap`
- Parity: none while packets arrive.

### Late packets are left out
- Kind: design
- What C# does: takes every packet as the newest.
- What Rust does: a packet sent before the newest one we have is dropped. The game controller
  sends on every network interface, so a copy can come by a longer way and bring back the command
  before. After a silence any packet is taken, so a game controller whose clock was set back is
  heard again after `silence_timeout`. Of two game controllers on one network the one whose clock
  is ahead is heard, and a warning says once a second that packets are left out.
- Test: `referee` test `rules::a_late_packet_does_not_bring_its_command_back`,
  `rules::an_older_clock_is_heard_after_a_silence`
- Parity: none for packets in order.

### A time limit of our own
- Kind: design
- What C# does: without a countdown a kick is over at once (the entry in base-msg.md).
- What Rust does: when the packets have no countdown, a kickoff or free kick is over after
  `kick_timeout` (10 s). The game controller always sends the countdown.
- Test: `referee` test `rules::no_countdown_is_not_time_up`
- Parity: none with a countdown.

### The keeper and the side survive a bad packet
- Kind: design
- TyrSharp: `Common/Data/Ssl/Gc/TeamInfo.cs:44`, `Soccer/Role/Goalie.cs:18` at 568d84c
- What C# does: a keeper id that no robot has leaves the team without a keeper.
- What Rust does: the last valid keeper and the last side that was sent stay.
- Test: `referee` test `rules::keepers_sides_and_limits_follow_every_packet`
- Parity: none for valid packets.

### One state for both teams
- Kind: design
- What C# does: `GameState`, `Color` and `Ready` are three fields, and each AI asks "ours or
  theirs" of them. `Color` keeps the team of the last command that had one.
- What Rust does: `GameState` carries the team where there is one, and nothing in the module knows
  which team we are.
- Test: none; it is the type.
- Parity: none.

## Open

- The module trusts two things of vision: that the first place it gives for a ball it has found
  again is a good one, and that `last_seen` is on our clock. A bad first place makes a kick out of
  nothing; a clock that runs behind keeps a penalty at `Ready`.
- Replayed on three league logs with `TYR_GAMELOG=<file> cargo test -p referee a_published_log`,
  which checks the rules of `invariants.rs` on every tick: RoboCup 2026 Division A RobôCin
  against TIGERs Mannheim (2026-07-05), Division B Warthog Robotics against TRAPS (2026-07-05),
  and RoboCup 2023 Division A TIGERs Mannheim against ZJUNlict (2023-07-09), which ends in a
  shootout. No check failed. Of 160 kicks, 153 ended by the ball, 3 by the countdown and 4 by
  the next command; the six penalties of the shootout went to `InPlay` 0.5 to 1 s after the
  normal start. Not in these logs: a penalty during normal play, a penalty whose ball never
  moves, and a game controller that goes silent while vision goes on.
