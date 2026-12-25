# Shell

How the stack stops, who commands a robot, and when ticks run. TyrSharp paths are at 568d84c.

### An emergency stop stays set
- Kind: bug
- TyrSharp: `Gui/Views/RobotDebugView.cs:419` and `:271`
- What C# does: a halt from the gamepad or the EMERGENCY STOP button sets `_halted`, and the
  next movement of a stick clears it. The halt goes to the selected robot only, and the AI's
  next command for that robot replaces it.
- What Rust does: the stop is a latch. It halts every robot of every source and stays until an
  explicit re-arm, which names the stop it lifts.
- Test: `tyr::safety::tests::a_stop_outlasts_every_input`,
  `tyr::safety::tests::a_rearm_lifts_only_the_stop_it_names`
- Parity: none.

### A robot has one owner
- Kind: bug
- TyrSharp: `Gui/Views/RobotDebugView.cs:360`, `Sender/ZmqRobotSender.cs:44`
- What C# does: the bench window and the AI's sender each have their own connection to the
  robot, so both command it and the last one wins.
- What Rust does: the arbiter takes each robot's command from its one owner and records who
  that is. A robot that changes hands during a tick of the AI halts for that tick. All commands
  for our own robots leave through one socket and carry the session of the run, and a robot obeys
  one session at a time, so a second program cannot take it away either.
- Test: `tyr::safety::tests::the_bench_and_the_ai_never_mix`,
  `tyr::safety::tests::a_robot_that_changes_hands_halts_for_that_tick`,
  `tyr/tests/live.rs::a_stack_that_restarts_takes_its_robots_over`
- Parity: none.

### Manual control obeys a referee halt
- Kind: bug
- TyrSharp: `Soccer/Ai.cs:159`
- What C# does: manual mode returns before the plays run. Halting for the referee is a play, so
  a manually controlled robot keeps moving. The bench window ignores the referee as well.
- What Rust does: manual and bench robots halt, unless `shell.safety.manual_ignores_halt` is
  set. A referee that went silent, or whose state is in a stale world, counts as its halt.
  When none was heard since the start they can move, for the lab.
- Test: `tyr::safety::tests::manual_and_bench_obey_a_referee_halt`,
  `tyr::safety::tests::the_referee_of_a_stale_world_moves_nothing`
- Parity: none.

### Manual control has a dead-man timeout
- Kind: bug
- TyrSharp: `Soccer/ManualControl.cs:277`
- What C# does: the last order is carried out for as long as the AI ticks, also when the window
  it came from hangs.
- What Rust does: the robots a person holds halt when nothing is heard for
  `shell.safety.manual_timeout`. They do not go back to the AI. Orders that waited in the socket while
  the stack hung count from when they can have arrived.
  Another client gets them only by taking over all of them, or releases all of them explicitly.
- Test: `tyr::safety::tests::a_silent_operator_halts_the_robots_they_hold`,
  `tyr::live::control::tests::the_robots_of_a_holder_that_is_gone_are_not_freed_by_the_way`
- Parity: none.

### No vision means halt
- Kind: bug
- TyrSharp: `Soccer/TeamRunner.cs:90`
- What C# does: the AI's tick returns when there is no new vision frame, so without vision no
  commands are sent at all.
- What Rust does: the AI ticks at its own rate, and robots it drives halt when the world is
  older than `shell.safety.world_timeout`.
- Test: `tyr::safety::tests::robots_that_need_vision_halt_without_it`
- Parity: mask commands while vision is silent.

### Old commands are not sent
- Kind: bug
- TyrSharp: `Sender/Runner.cs:29` and `:38`
- What C# does: queues commands without a limit, sends each one however old it is, and sends
  nothing while the AI hangs.
- What Rust does: the link sends halt when the newest commands are older than
  `shell.safety.commands_timeout`. When the team's thread hangs, the housekeeping thread sends the
  halts on every link. Our own robots also stop by themselves after 100 ms without a command.
- Test: `tyr::safety::tests::the_link_halts_on_a_stop_or_on_silence`,
  `tyr::safety::tests::robots_halt_when_the_ai_stops_ticking`,
  `tyr::live::tests::a_team_whose_thread_hangs_is_halted`,
  `tyr::live::tests::a_robot_whose_team_hangs_is_halted`
- Parity: none.

### Robots halt when nobody could stop them
- Kind: design
- TyrSharp: `Gui/Views/RobotDebugView.cs:419`
- What C# does: the stop button is handled by the thread that draws the window. While that hangs
  nothing can stop the robots, and nothing notices.
- What Rust does: one thread takes the orders of the GUI and looks after the others. The threads that
  send commands watch it, and halt every robot that would move when it has not run for
  `shell.safety.housekeeping_timeout`. The halt says nothing about the kicker, so our own robots keep
  their charge for a second. It ends by itself.
- Test: `tyr::live::tests::robots_halt_while_housekeeping_hangs`,
  `tyr::safety::tests::a_robot_that_nobody_could_stop_halts`,
  `tyr/tests/live.rs::orders_that_waited_while_the_driver_hung_move_nothing`
- Parity: none.

### A robot without a command is told to halt
- Kind: bug
- TyrSharp: `Soccer/Ai.cs:138`
- What C# does: leaves a robot that vision does not see out of the commands, so it hears
  nothing and is left with its last command.
- What Rust does: every robot id gets a command, and those the AI left out get a halt. Every one
  of our own robots that is on the network is sent it, whether or not vision sees the robot.
- Test: `tyr::safety::tests::a_robot_the_ai_left_out_is_told_to_halt`,
  `tyr::live::link::tests::robots_that_are_there_are_commanded_and_no_others`
- Parity: mask halts for robots that C# has no command for.

### Our robots obey one team
- Kind: bug
- TyrSharp: `Sender/ZmqRobotSender.cs:74`, `Sender/Nrf.cs:50`, `Sender/Runner.cs:40`
- What C# does: every sender gets the commands of both teams, and only the simulator's looks at
  the colour. When both AIs run, robot 3 gets the commands for yellow 3 and for blue 3 in turn.
- What Rust does: the robots play for `shell.network.robots.team`, and the commands of the other
  team never reach them.
- Test: `tyr/tests/live.rs::a_real_robot`,
  `tyr::live::link::tests::the_other_team_has_no_wire_to_the_robots`
- Parity: none.

### A panic in a tick does not end the stack
- Kind: bug
- TyrSharp: `Common/Runner/RunnerSync.cs:108`
- What C# does: nothing catches an exception of a tick. On a thread of its own that ends the
  whole process, and no halt is sent.
- What Rust does: the panic is caught and counted, that tick halts, the module starts from fresh
  state, and several panics within `shell.safety.panic_window` set the emergency stop.
- Test: `tyr::guard::tests::a_panic_becomes_a_value`,
  `tyr::safety::tests::repeated_panics_trip_the_latch`
- Parity: none.

### An impossible bench or manual order is a halt
- Kind: bug
- TyrSharp: `Gui/Views/RobotDebugView.cs:350`
- What C# does: sends the numbers of the bench window as they are. (A slider takes any number
  that is typed into it.)
- What Rust does: an order with a number that is not finite or far beyond what a robot can do
  is a halt, and the recording says so.
- Test: `tyr::safety::tests::an_impossible_order_is_a_halt`
- Parity: none.

### The last command is a halt
- Kind: bug
- TyrSharp: `Gui/Program.cs:12`, `Sender/Runner.cs:54`
- What C# does: closing the window disposes the sender, which closes its sockets. The robots
  are left with whatever they were last told.
- What Rust does: Ctrl+C, a termination request and a closed terminal only set a flag, and
  `halt_all` builds the commands that the housekeeping thread repeats on every link for
  `shell.safety.final_halt` before the process exits, also when a team's thread hangs. The third
  such signal ends the process without a halt, for when it hangs.
- Test: `tyr::safety::tests::the_final_halt_reaches_every_robot`,
  `tyr/tests/live.rs::the_last_thing_the_robots_hear_is_a_halt`,
  `tyr/tests/live.rs::a_robot_behind_a_bad_network`,
  `tyr::live::tests::a_thread_that_hangs_does_not_stop_the_final_halt`,
  `tyr::live::tests::the_last_thing_a_robot_hears_is_a_halt`,
  `tyr/tests/signals.rs`
- Parity: none.

### Ticks stay on a fixed grid
- Kind: design
- TyrSharp: `Common/Runner/RunnerSync.cs:112`
- What C# does: the next tick is due one period after the last one began, so each late start
  moves all later ticks, and a tick that overran is followed by the next one at once.
- What Rust does: ticks are due on a fixed grid. After an overrun the next one waits for the
  next whole period, and overruns are counted.
- Test: `tyr::ticker::tests::lateness_does_not_add_up`,
  `tyr::ticker::tests::an_overrun_skips_to_the_next_whole_period`
- Parity: tick times differ.
