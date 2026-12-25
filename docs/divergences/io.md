# io

## Protocols (`proto`)

### Time left in the stage is read wrong
- Kind: bug
- TyrSharp: `Common/Data/Ssl/Gc/Referee.cs:40` at 568d84c
- What C# does: declares `stage_time_left` as a plain `long`. The league file says `sint64`, whose
  zigzag encoding protobuf-net only uses when told to. Two seconds left reads as four, and two
  seconds over reads as four seconds left (less 1 µs) instead of a negative time. Found by comparing
  the types; nothing in TyrSharp shows or uses the value.
- What Rust does: the generated code decodes `sint64`.
- Test: `proto::league::stage_time_left_is_zigzag`
- Parity: mask `stage_time_left`.

### Incomplete packets are accepted
- Kind: bug
- TyrSharp: `Common/Data/Ssl/Gc/Referee.cs:46`, `Common/Data/Ssl/Simulation/RobotFeedback.cs:8` at
  568d84c
- What C# does: protobuf-net does not report a missing required field on reading. A referee packet
  without a `command` field is a HALT, and simulator feedback without an id is for robot 0. An
  unknown command number goes through as an undefined enum value. Empty packets are already dropped
  (`Common/Network/UdpSocket.cs:144`), and so are those that protobuf-net fails to parse (:151).
- What Rust does: `vision::decode`, `referee::decode` and `sim::decode_feedback` reject a missing
  required field, and `referee::decode` an unknown command. An unknown stage goes through as its
  number, as in C#. An unknown value in an optional enum field counts as absent. An empty packet is
  an error, except from a simulator, where it is a reply with no errors and no feedback.
- Test: `proto::league::{an_empty_packet_is_rejected,
  a_referee_packet_without_a_required_field_is_rejected,
  a_missing_field_in_a_nested_message_is_rejected, unknown_enum_values,
  a_simulator_reply_with_nothing_to_say_is_empty}`
- Parity: none for packets from the real game controller, vision and simulators.

### A command that is not finite is a halt
- Kind: design
- TyrSharp: `Sender/Nrf.cs:77`, `Sender/ZmqRobotSender.cs:85` at 568d84c
- What C# does: sends a NaN or infinite velocity or angle to the robot.
- What Rust does: `encode` writes a halt for that robot instead. The newer robots also drop such a
  datagram when another program sends it.
- Test: `proto::robot::nrf::tests::a_motion_that_cannot_be_sent_is_a_halt`,
  `proto::robot::udp::tests::a_command_that_is_not_finite_is_a_halt`
- Parity: none.

### Robot ids above 15 are refused
- Kind: design
- TyrSharp: `Common/Network/RobotDiscovery.cs:53` at 568d84c
- What C# does: accepts any id from 0 to 255 in a discovery beacon and opens connections to it.
- What Rust does: `Beacon::decode` returns an error.
- Test: `proto::robot::udp::tests::bad_datagrams_are_refused`
- Parity: none.

## Sockets (`io::udp`, `io::robots`, `io::discovery`)

### The newer robots are reached by UDP datagrams
- Kind: design
- TyrSharp: `Sender/ZmqRobotSender.cs:11`, `Common/Network/ZmqSender.cs:17`,
  `Common/Network/ZmqReceiver.cs:19`, `Common/Network/RobotDiscovery.cs:19` at 568d84c
- What C# does: opens two ZeroMQ connections over TCP to each robot. A PUSH socket carries two protobuf
  messages per command, `MikonaCommand` for the capacitors and `RobotCommand`, and a SUB socket
  receives eight kinds of status message. Angles are degrees, the velocity is multiplied by 1.2, and a
  kick is a power. A beacon starts with `RBCN`.
- What Rust does: sends one UDP datagram per robot and tick that says everything the robot is to do, and
  gets one datagram that holds the whole status. Nothing is acknowledged or sent again. Sequence
  numbers, sessions, a timeout of 100 ms on the robot and numbered kicks make a lost, copied or
  overtaken datagram harmless. All units are SI: angles are radians, the gain of 1.2 is gone, and a kick
  is the speed of the ball in m/s with a bit for the chipper. A beacon has the header of the other
  datagrams. [robot-link.md](../robot-link.md) is the specification. Decided by Ali on 2026-12-25,
  because the firmware is being rewritten. It has not been run against a robot; in the tests the robot is
  `proto::robot::udp::Firmware`.
- Test: `proto::robot::udp::tests::{beacon_layout, command_layout, status_layout,
  a_robot_obeys_the_newest_command_of_one_session, a_robot_stops_when_the_commands_do,
  a_kick_is_fired_once}`, `io::robots::tests::{a_bad_network_only_costs_time, either_end_can_restart}`
- Parity: none on the wire.

### A cable plugged in after the start is never used
- Kind: bug
- TyrSharp: `Common/Network/UdpReceiver.cs:80`, `Common/Network/UdpSocket.cs:288` at 568d84c
- What C# does: joins the multicast group on the interfaces that are up when the socket is opened.
  The watchdog that opens it again only runs after a first packet has arrived, so a stream that was
  not there at the start stays silent until a restart. Found by reading.
- What Rust does: `Receiver::follow` joins on new interfaces. The shell looks at the interfaces every
  second and calls it when they changed.
- Test: `io::udp::tests::an_interface_that_appears_later_is_joined`
- Parity: none.

### Other multicast groups on the same port are received
- Kind: bug
- TyrSharp: `Common/Network/UdpSocket.cs:236` at 568d84c
- What C# does: binds to all addresses. On Linux such a socket also gets every group that any other
  program on the machine joined on that port, so the stack reads the vision of a second field when
  the two differ only in the group. Confirmed with a small Python program that opens its sockets the
  same way.
- What Rust does: binds to the group on Linux and macOS, and on Linux accepts it only from the
  interfaces it joined on. Windows does not mix groups.
- Test: `io::udp::tests::{another_group_on_the_same_port_is_not_heard,
  the_group_on_another_interface_is_not_heard}`
- Parity: none.

### Commands queue for a robot that does not answer
- Kind: bug
- TyrSharp: `Common/Network/ZmqSender.cs:32,90` at 568d84c
- What C# does: sends on a PUSH socket with the default options, which keeps up to 1000 messages (500
  commands, 5 s at 100 Hz) for a peer that is not connected and delivers them, oldest first, when it
  connects. When the queue is full, the send blocks the thread that serves all robots. Robot
  discovery closes the socket 3 s after the last beacon, which limits this to robots that still send
  beacons. C++ Tyr sets a send timeout, a short queue, `ZMQ_IMMEDIATE` and no linger
  (`source/sender/zmq_robot_sender.cpp:113`). Confirmed with libzmq 4.3.5, whose defaults NetMQ
  copies; not run with NetMQ itself.
- What Rust does: sends datagrams, for which neither end keeps a queue until the other answers. A robot
  drops a command that arrives after a newer one, stops by itself when it has accepted none for 100 ms,
  and discharges its kicker 1 s after the last one that said to charge. A command carries no time, so one that the network itself held
  back is obeyed if nothing newer has arrived; the next one replaces it.
- Test: `proto::robot::udp::tests::{a_robot_obeys_the_newest_command_of_one_session,
  a_robot_stops_when_the_commands_do}`, `io::robots::tests::a_bad_network_only_costs_time`
- Parity: none.

### Two robots with one id take turns
- Kind: bug
- TyrSharp: `Common/Network/RobotDiscovery.cs:60` at 568d84c
- What C# does: the last beacon wins. Two robots set to the same id take the connection from each other
  at every beacon, and each gets a part of the commands. Found by reading.
- What Rust does: an address keeps its id until the robot expires. `on_datagram` reports a beacon with
  that id from another address as `Sighting::Conflict` and marks the robot as contested. Nobody knows
  which of the two is on the field, so the shell commands neither until one of them has been silent
  for 3 s, and both stop by their own timeouts. A robot that really changes its address is found again
  once the old one has expired.
- Test: `io::discovery::tests::a_robot_is_new_once_and_keeps_its_id`,
  `tyr::live::robots::tests::two_robots_with_one_id_are_both_left_alone`
- Parity: none with unique ids.

### A change of address can be lost
- Kind: bug
- TyrSharp: `Common/Network/UdpReceiver.cs:72`, `Common/Network/ZmqReceiver.cs:97` at 568d84c
- What C# does: clears the requested address after it has opened the new socket. A second change that
  another thread makes in between is cleared with it, and the receiver stays on the first one. Found
  by reading.
- What Rust does: nothing changes the address of an open socket. The thread that owns it opens
  another. The address of a robot is an argument of each send.
- Test: none, there is no shared request to lose.
- Parity: none.

### Multicast on a card without a cable
- Kind: design
- TyrSharp: `Common/Network/UdpSocket.cs:288` and `:339` at 568d84c
- What C# does: joins on the interfaces with a working link. Only when there is none, it joins on the
  default one, so a simulator on the same machine is heard through an unplugged card, unless some other
  interface is up.
- What Rust does: on Linux and macOS joins on every interface that is switched on, and leaves and joins
  again when its cable goes in or out. Windows reports only working links. There is no other fallback.
- Test: `io::udp::tests::a_card_without_a_cable_is_joined_and_joined_again_when_it_gets_one`
- Parity: none.

### Multicast on loopback
- Kind: design
- TyrSharp: `Common/Network/UdpSocket.cs:289` at 568d84c
- What C# does: does not join on the loopback interface, so it does not hear a simulator or game
  controller that sends there.
- What Rust does: joins on loopback too, unless the config names one interface.
- Test: `io::udp::tests::two_receivers_share_a_group_and_port`
- Parity: none.

## Control socket (`io::control`)

### The GUI gives its orders over a socket
- Kind: design
- TyrSharp: `Gui/Views/ManualControlView.cs:122`, `Gui/Views/ConfigsView.cs:368` at 568d84c
- What C# does: the GUI runs in the process of the stack and sets its statics and config directly.
- What Rust does: the GUI is another process and sends each order over TCP on 127.0.0.1, which the
  stack polls. Every order gets a reply. A client that does not read its replies is dropped, and so is
  a connection from a build with another protocol version. Any program on the machine can connect.
  A socket can hold orders back while the stack hangs, which a call in the same process cannot. So a
  client gives up when 64 of its orders have no reply (`MAX_UNANSWERED`), each order by hand counts
  from the earliest time at which it can have arrived, and a stop is handled before everything else.
  Several clients can connect, but only one at a time holds robots by hand, and lifting a stop has to
  name it, so that it cannot undo one that another person sets meanwhile.
- Test: `control::{every_request_is_answered, a_client_that_does_not_read_is_dropped,
  a_client_with_the_wrong_magic_or_version_is_closed, a_stack_that_hangs_gets_no_backlog,
  a_request_is_as_old_as_the_last_time_nothing_waited, a_stop_is_handled_before_everything_else}` in
  `crates/io/tests`, `one_client_at_a_time_holds_robots` in `crates/tyr/tests/live.rs`,
  `tyr::safety::tests::a_rearm_lifts_only_the_stop_it_names`
- Parity: none.

## Conversion in (`io::convert`)

### A robot without an orientation faces +x
- Kind: bug
- TyrSharp: `Vision/Tracking/RobotTracker.cs:68`, `:114` and `:126` at 568d84c
- What C# does: `orientation` is optional on the wire, and a missing one is read as 0 with
  `GetValueOrDefault`. The heading filter then takes it for a measurement of 0°. Found by reading.
- What Rust does: `RobotDetection::angle` is `None`.
- Test: `io::convert::vision::tests::a_detection_frame`
- Parity: none while every detection has an orientation.

### A camera without a derived position is at the field centre, on the ground
- Kind: bug
- TyrSharp: `Common/Data/Ssl/Vision/Geometry/CameraCalibration.cs:99`,
  `Vision/Util/BallProjection.cs:22` at 568d84c
- What C# does: `derived_camera_world_t*` are optional, and missing ones become 0. With a camera at
  height 0 the scale in `ProjectToGround` is 0, so every ball in the air projects to (0, 0) and no
  chip can be fitted. Found by reading and working the formula through.
- What Rust does: works the position out from the quaternion and translation that every calibration
  has. A calibration that gives no usable position is left out and counted.
- Test: `io::convert::vision::tests::{a_camera_position_is_worked_out_when_it_is_not_sent,
  any_camera_pose_is_recovered}`
- Parity: none when vision sends the derived position.

### A missing placement position is the field centre
- Kind: bug
- TyrSharp: `Common/Data/Ssl/Gc/Referee.cs:73` at 568d84c
- What C# does: `DesignatedPosition` is not nullable, so a missing one is (0, 0), which
  `Soccer/Tactics/BallPlacement.cs:82` would place the ball at.
- What Rust does: `raw::Referee::designated_position` is `None`.
- Test: `io::convert::referee::tests::what_is_not_sent_is_none`
- Parity: none for packets that have it.

### An unknown side is taken for blue on the left
- Kind: bug
- TyrSharp: `Common/Data/Ssl/Gc/Referee.cs:80` at 568d84c
- What C# does: a missing `blue_team_on_positive_half` reads as false, and both teams get a side.
- What Rust does: `raw::Referee::positive_half` is `None`, and the referee module decides.
- Test: `io::convert::referee::tests::what_is_not_sent_is_none`
- Parity: none for packets that have it.

### Absurd times are refused
- Kind: design
- TyrSharp: `Common/Data/Ssl/Gc/Referee.cs:29,58,106` at 568d84c
- What C# does: takes any number as a time.
- What Rust does: a vision or referee packet with a time before 1970 or after 2255 is an error, and an
  action time of more than a day either way is `None`.
- Test: `io::convert::referee::tests::{bad_required_values_are_errors,
  an_action_time_beyond_a_day_is_none}`,
  `io::convert::vision::tests::a_frame_without_a_usable_time_is_an_error`
- Parity: none.

### Bad detections are left out
- Kind: design
- TyrSharp: `Vision/Camera.cs:152` at 568d84c
- What C# does: passes on NaN and infinite coordinates, ids above 15, and robots without an id, which
  share one tracker per team. It takes any confidence and any orientation too.
- What Rust does: leaves them out and counts them in `CameraFrame::dropped`, together with
  detections with a confidence outside 0 to 1 or an orientation of more than two turns.
- Test: `io::convert::vision::tests::{bad_detections_are_left_out_and_counted,
  too_many_detections_are_counted}`
- Parity: mask robots without an id.

### Simulator feedback is per team and expires
- Kind: bug
- TyrSharp: `Sender/Simulator.cs:110`, `Soccer/TeamRunner.cs:103` at 568d84c
- What C# does: see "Simulator feedback reaches both teams" and "Ball contact from the simulator never
  expires" in [base-msg.md](base-msg.md).
- What Rust does: `sim_feedback` writes into the `Feedback` of one team, which the caller chooses by
  socket, and `expire` removes robots that went silent.
- Test: `io::convert::feedback::tests::{simulated_contact, a_silent_robot_is_removed}`
- Parity: `HasBallContact` in simulation.

## Conversion out (`io::convert`)

What the C# senders (at 568d84c) put on the wire, and what Rust sends. The simulators take physical
units, so those rows are physics, and so do the newer robots in Rust, over the UDP link that replaced ZeroMQ.
The older robots take device units that no source documents, so those are a calibration (`LinkCfg::nrf`)
whose defaults send what TyrSharp sent.

| | NRF (`Sender/Nrf.cs`) | ZeroMQ (`Sender/ZmqRobotSender.cs`), in Rust UDP | Simulator (`Sender/Simulator.cs`) |
|---|---|---|---|
| Speed | C#: mm/s ÷ 22 (:77). Rust: same | C#: m/s × 1.2 (:88). Rust: m/s, no gain | m/s (:70). Rust: same |
| Turning | target and current angle, degrees. Rust: same | C#: target and current angle, degrees. Rust: both in radians | rad/s: 5.7 per second of error (:48). Rust: same, `sim.turn_gain` |
| Flat kick | calibrated per robot (:85). Rust: same | C#: m/s × 0.7, no limit, in the field `chip` (:92). Rust: `kick_speed` in m/s with `chip` clear, limited to 6500 mm/s, with a correction per robot (`udp.kickers`) that by default does nothing | **mm/s sent as m/s** (:55). Rust: m/s |
| Chip | power up to 150, calibrated (:94). Rust: power from the distance | C#: 5 or nothing, in the field `shoot` (:93). Rust: `kick_speed` in m/s from the distance and `chip_angle`, with `chip` set, limited and corrected alike | **power × 5 as m/s** (:59). Rust: m/s from the distance |
| Dribbler | not sent. Rust: same, the format has no field | C#: speed, and force **5 N when none was asked for** (:95). Rust: m/s and N as asked | **the number sent as rpm** (:77). Rust: rpm from the surface speed |
| Capacitors | not sent. Rust: same, the format has no field | C#: charge, or **discharge in every halt** (:82). Rust: `charge` while the robot plays, `discharge` only when the halt says so, else neither (below) | not sent. Rust: same |
| Halt | a separate frame. Rust: same | C#: `halted`. Rust: `halt`, with every number zero | **not sent**. Rust: everything zero |

### Simulator kicks and dribbler are in the wrong units
- Kind: bug
- TyrSharp: `Sender/Simulator.cs:55`, `:59` and `:77` at 568d84c
- What C# does: asks for 3000 m/s where it means 3, for 175 m/s for a chip of power 35, and for 2 rpm
  where it means 2 m/s of surface speed. The protocol wants m/s and rpm. C++ Tyr divides the kick by
  1000 (`source/sender/simulator.cpp:28`); the C# port lost it.
- What Rust does: a flat kick is its speed in m/s. A chip of distance `d` at angle `a` is
  `sqrt(g d / sin 2a)`, with 45° by default. The dribbler is `speed / (2π r)` turns, with the radius
  `sim.dribbler_radius`.
- Test: `io::convert::command::tests::{simulated_kicks, a_chip_lands_where_it_was_asked_to,
  simulated_dribbler}`
- Parity: every kick, chip and dribble in simulation.

### The dribbler gets a force when it is off
- Kind: bug
- TyrSharp: `Sender/ZmqRobotSender.cs:95` at 568d84c
- What C# does: replaces a force of 0 by 5 N, also for a robot whose dribbler is off. C++ Tyr sends 0
  then (`source/sender/zmq_robot_sender.cpp`). What that firmware does with a force and no speed is
  not known.
- What Rust does: `robot_command` sends the force that was asked for, and 0 when the dribbler is off.
- Test: `io::convert::command::tests::network_robots_are_sent_si_units`
- Parity: mask `dribbler_force` where the AI asked for none.

### A chip has a distance
- Kind: design
- TyrSharp: `Sender/Nrf.cs:94` at 568d84c
- What C# does: scales a chip "power" of 35 to 150 that has no unit.
- What Rust does: turns the distance into a launch speed and that into a power. To keep the measured
  coefficients, one m/s stands for 20 of the old power. That comes from C++ Tyr's simulator
  (`source/sender/simulator.cpp:33`), the one place that gives the power a meaning. It has not been
  checked on a robot. By it, 35 is a chip of 0.31 m, 50 of 0.64 m, 80 of 1.63 m and 150 of 5.7 m.
- Test: `io::convert::command::tests::radio_frames_match_tyrsharp`
- Parity: none for the powers TyrSharp uses.

### Every kick is limited to the legal speed
- Kind: design
- TyrSharp: `Sender/ZmqRobotSender.cs:92` at 568d84c
- What C# does: limits the flat kick on the radio link only.
- What Rust does: `max_kick_speed`, 6500 mm/s, holds for flat kicks and chips on every link.
- Test: `io::convert::command::tests::{simulated_kicks, radio_frames_match_tyrsharp,
  network_robots_are_asked_for_the_speed_of_a_kick}`
- Parity: none, the AI asks for 6500 at most.

### Speed and dribbler are limited
- Kind: design
- TyrSharp: `Sender/Nrf.cs:77`, `Sender/ZmqRobotSender.cs:88,94`, `Sender/Simulator.cs:48,70,77` at
  568d84c
- What C# does: sends any speed the AI asks for.
- What Rust does: `max_speed` (6000 mm/s, by the length of the velocity), `max_dribbler_speed` (10 m/s)
  and `max_dribbler_force` (20 N) hold on every link. A turning rate is only sent to simulators and is
  limited by `max_angular_speed` (20 rad/s; half a turn of error asks for 18). A dribbler force below 0
  is sent as 0.
- Test: `io::convert::command::tests::{huge_commands_are_limited_on_every_link,
  the_limits_can_be_lowered}`
- Parity: none while the AI asks for less than 6 m/s.

### A robot without a good command is told to halt
- Kind: design
- TyrSharp: `Soccer/Ai.cs:138`, `Sender/Simulator.cs:45` at 568d84c
- What C# does: sends nothing to a robot that vision does not see, and ignores `Halted` in simulation.
- What Rust does: on every link a robot that is absent, halted, or has a number that is not finite in
  any field gets a halt. A simulator only gets commands for the robots that the caller names, because
  it answers a command for a robot it does not have with an error.
- Test: `io::convert::command::tests::{everything_that_is_not_a_good_command_is_a_halt,
  a_simulator_gets_commands_for_the_robots_it_has}`
- Parity: mask robots that C# sends nothing to.

### Only some halts discharge the kicker
- Kind: design
- TyrSharp: `Sender/ZmqRobotSender.cs:82` at 568d84c
- What C# does: tells the capacitors to discharge for as long as a robot is halted, and to charge
  otherwise. A robot that vision does not see is sent nothing and keeps its charge. A halt is the only
  time it discharges, apart from the checkbox of the bench tool (`Gui/Views/RobotDebugView.cs:368`).
  C++ Tyr skips halted robots before it fills the message (`source/sender/zmq_robot_sender.cpp:150`),
  so it never discharges.
- What Rust does: an absent robot is told to halt, so discharging on every halt would empty the kicker at
  every occlusion. A command therefore says one of three things about the capacitors: charge, leave them
  as they are, or discharge. `robot_command` sends `charge` for a robot that plays, `discharge` for a halt
  with the flag `RobotCommand::discharge`, and neither for any other halt and for an absent robot. The
  shell sets the flag when people may handle the robots: the referee's halt (also a referee that went
  silent, and for robots of the AI one that was never heard), the emergency stop, a team that is
  switched off (its robots that nobody holds), and the final halt at the end of a run. It looks at each
  of these and not at the one cause that the recording gives for a halt, so a referee's halt discharges
  also when vision or a person's controller is silent at the same time. Every other halt (the robot or
  the whole picture lost, a person's controller silent, a broken command, a thread that hangs, the AI
  telling a robot to stand still) leaves them. The rule is one function, `people_may_come` in
  `tyr::safety`. Leaving them lasts a second: a robot that has not been told to charge for 1 s discharges
  by itself, whether it hears halts or nothing at all.
- Test: `io::convert::command::tests::only_a_halt_that_says_so_discharges`,
  `proto::robot::udp::tests::a_robot_stops_when_the_commands_do`,
  `proto::robot::udp::tests::a_robot_that_is_only_halted_does_not_stay_charged`,
  `tyr::safety::tests::{only_people_on_the_field_discharge, a_halt_discharges_whatever_else_is_wrong}`
- Parity: mask what halted robots are told about their capacitors.

### Flat and chip are crossed over ZeroMQ
- Kind: design
- TyrSharp: `Sender/ZmqRobotSender.cs:92` at 568d84c
- What C# does: sends a flat kick in the field `chip` and a chip in the field `shoot`. C++ Tyr does the
  same (`source/sender/zmq_robot_sender.cpp:165`), so it is probably deliberate. TyrSharp's bench tool
  does not cross them (`Gui/Views/RobotDebugView.cs:354`), so its SHOOT button fires the kicker that the
  AI chips with.
- What Rust does: a command has one `kick_speed` and a bit `chip` that means the chipper, so there is
  nothing to cross. Which coil is which is known to the firmware alone.
- Test: `io::convert::command::tests::network_robots_are_asked_for_the_speed_of_a_kick`
- Parity: none on the wire.

## Game logs (`io::gamelog`)

### A file that is not a game log is refused
- Kind: design
- TyrSharp: `Vision/SslLogFile.cs:81` at 568d84c
- What C# does: with a wrong header it reads the file as messages from the first byte, and it does not
  look at the version. A damaged or cut file ends early with a log line.
- What Rust does: a wrong header or version is an error. A cut or damaged file gives the messages
  before the damage and then an error. A message whose only fault is a receive time before 1970 or
  after 2255 is skipped.
- Test: `io::gamelog::tests::{bad_headers, a_cut_file_gives_what_came_before,
  a_length_field_is_not_trusted, a_message_with_a_bad_time_is_skipped}`
- Parity: none for good logs.
