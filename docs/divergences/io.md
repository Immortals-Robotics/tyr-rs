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
- TyrSharp: `Common/Data/Ssl/Gc/Referee.cs:28`, `Common/Data/Ssl/Simulation/RobotFeedback.cs:8` at
  568d84c
- What C# does: protobuf-net does not report a missing required field on reading. An empty or cut
  referee packet is a HALT at time zero, and simulator feedback without an id is for robot 0. An
  unknown command number goes through as an undefined enum value.
- What Rust does: `vision::decode`, `referee::decode` and `sim::decode_feedback` reject an empty
  packet, a missing required field, and an unknown command or stage. An unknown value in an optional
  enum field counts as absent.
- Test: `proto::league::{an_empty_packet_is_rejected,
  a_referee_packet_without_a_required_field_is_rejected,
  a_missing_field_in_a_nested_message_is_rejected, unknown_enum_values}`
- Parity: none for packets from the real game controller, vision and simulators.

### A command that is not finite is a halt
- Kind: design
- TyrSharp: `Sender/Nrf.cs:77`, `Sender/ZmqRobotSender.cs:85` at 568d84c
- What C# does: sends a NaN or infinite velocity or angle to the robot.
- What Rust does: `encode` writes a halt for that robot instead.
- Test: `proto::robot::nrf::tests::a_motion_that_cannot_be_sent_is_a_halt`,
  `proto::robot::zmq::tests::a_command_that_is_not_finite_is_a_halt`
- Parity: none.

### Robot ids above 15 are refused
- Kind: design
- TyrSharp: `Common/Network/RobotDiscovery.cs:53` at 568d84c
- What C# does: accepts any id from 0 to 255 in a discovery beacon and opens connections to it.
- What Rust does: `Beacon::decode` returns an error.
- Test: `proto::robot::tests::beacon_rejects_bad_input`
- Parity: none.

## Sockets (`io::udp`, `io::zmq`, `io::discovery`)

### A cable plugged in after the start is never used
- Kind: bug
- TyrSharp: `Common/Network/UdpReceiver.cs:80`, `Common/Network/UdpSocket.cs:288` at 568d84c
- What C# does: joins the multicast group on the interfaces that are up when the socket is opened.
  The watchdog that opens it again only runs after a first packet has arrived, so a stream that was
  not there at the start stays silent until a restart. Found by reading.
- What Rust does: `Receiver::rejoin` follows the interfaces and joins on new ones. The shell calls it
  periodically.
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
- What Rust does: sends now or fails, and throws away what the OS still holds when a send times out.
- Test: `io::zmq::tests::a_dead_robot_fails_fast_and_nothing_queues`
- Parity: none.

### A change of address can be lost
- Kind: bug
- TyrSharp: `Common/Network/UdpReceiver.cs:72`, `Common/Network/ZmqReceiver.cs:97` at 568d84c
- What C# does: clears the requested address after it has opened the new socket. A second change that
  another thread makes in between is cleared with it, and the receiver stays on the first one. Found
  by reading.
- What Rust does: nothing changes the address of an open socket. The thread that owns it opens
  another.
- Test: none, there is no shared request to lose.
- Parity: none.

### Multicast on loopback
- Kind: design
- TyrSharp: `Common/Network/UdpSocket.cs:289` at 568d84c
- What C# does: does not join on the loopback interface, so it does not hear a simulator or game
  controller that sends there.
- What Rust does: joins on loopback too, unless the config names one interface.
- Test: `io::udp::tests::two_receivers_share_a_group_and_port`
- Parity: none.

## Open: what the senders put on the wire

`proto` defines the formats and does not convert. These are the disagreements between the C#
senders (at 568d84c) that the conversion in `io` has to settle. They become entries when it does.

| | NRF (`Sender/Nrf.cs`) | ZeroMQ (`Sender/ZmqRobotSender.cs`) | Simulator (`Sender/Simulator.cs`) |
|---|---|---|---|
| Speed | mm/s ÷ 22 (:77) | m/s × 1.2 (:88) | m/s (:70) |
| Turning | target and current angle, degrees | target and current angle, degrees | rad/s: angle error in degrees ÷ 10, a gain of 5.7 per second (:48) |
| Flat kick | mm/s limited to 6500, ÷ 1000, per-robot calibration, whole number 0 to 100 (:85) | m/s × 0.7, no limit, **in the field `chip`** (:92) | the mm/s number **sent as m/s** (:55) |
| Chip | power limited to 150, per-robot calibration, whole number 0 to 100 (:94) | **5 or nothing**: 5 when above 10 and there is no flat kick, in the field `shoot` (:93) | power × 5 as m/s at 45° (:59) |
| Dribbler | not sent | speed, and a force that is **5 N when none was asked for**, also with the dribbler off (:95) | the speed number **sent as rpm** (:77) |
| Halt | a separate frame | `halted`, and the capacitors discharge (:81) | not sent |

- **The chip has no unit.** The AI asks for a chip as a power (35 to 150 in the config). NRF scales
  it, ZeroMQ only tests it, the simulator turns 35 into 175 m/s.
- **Flat and chip are crossed over ZeroMQ.** C++ Tyr does the same
  (`source/sender/zmq_robot_sender.cpp:165`), so it is probably deliberate. TyrSharp's bench tool
  does not cross them (`Gui/Views/RobotDebugView.cs:354`), so its SHOOT button fires the kicker that
  the AI chips with. The firmware source is needed to say which name is wrong.
- **The simulator's kick speed is a bug.** The protocol wants m/s. C++ Tyr divides by 1000
  (`source/sender/simulator.cpp:28`); the C# port lost it and asks for 3000 m/s where it means 3.
  C++ Tyr also uses chip ÷ 20 (:33), not × 5.
- **The dribbler speed is not rpm.** The simulation protocol wants rpm. The AI's value is 2, and
  TyrSharp's bench tool labels it m/s.
- **C++ Tyr differs over ZeroMQ** in three ways: it limits the flat kick to 6500 mm/s, sends no force
  when the dribbler is off, and sends nothing at all to a halted robot, where C# sends `halted`.
