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
