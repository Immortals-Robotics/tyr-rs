# The robot link

How Tyr and the newer robots talk: plain UDP datagrams over the team's Wi-Fi. This is the
specification for the firmware. Version 1.

The same rules exist as code in `crates/proto/src/robot/udp.rs`. `Firmware` there is the robot's
side in about a hundred lines, and it is the robot in Tyr's tests. Where this text and that code
disagree, one of them has a bug: say so.

## Overview

| Datagram | From | To | When |
|---|---|---|---|
| Beacon, 5 bytes | robot | broadcast, UDP port 5669 | every 200 ms, always |
| Command, 44 bytes | Tyr | the robot's address, UDP port 5671 | every tick, 50 to 100 times a second |
| Status, 104 bytes | robot, from port 5671 | the address and port the command came from | every 10 ms while somebody commands it |

A robot announces itself with beacons. Tyr learns its address from them and sends it commands.
The robot reports to whoever commands it.

Every command is complete: it says everything the robot is to do, and the newest one replaces
the one before. Nothing is acknowledged and nothing is sent again. A lost command is made up for
by the next one a few milliseconds later. Four rules make that safe:

1. **Sequence numbers.** A command that arrives after a newer one is dropped.
2. **Sessions.** A robot obeys one program at a time.
3. **Timeouts.** A robot that hears no command for 100 ms stops by itself, and one that is not
   told to charge for 1 s discharges by itself.
4. **Kick ids.** A kick is named by a number, and the robot does not fire again while that
   number is the one it fired last, however many commands carry it.

## Rules for every datagram

- Integers are little-endian. Numbers are IEEE 754 single precision (`float`), little-endian.
  Units are SI: m/s, radians, newtons, volts.
- Every datagram starts with the same five bytes:

  | Byte | Content |
  |---|---|
  | 0, 1 | `0x49 0x4D`, the letters `IM` |
  | 2 | version, 1 |
  | 3 | type: 1 beacon, 2 command, 3 status |
  | 4 | robot id, 0 to 15 |

- Bit 0 is the least significant bit of a byte, the one with the value 1.
- Drop a datagram when: it is shorter than its type's length; the first two bytes are not `IM`;
  the version is not 1; the type is not the one expected on that port; the robot id is above 15;
  any number in it is NaN or infinite; or, for a status, `kicker` is above 3. A robot also drops
  a command whose robot id is not its own.
- No datagram is longer than 1023 bytes.
- **Accept a datagram that is longer** than its type's length and ignore the rest. Fields can
  then be added at the end without a new version. A new version means that existing fields
  changed.
- Bits and bytes marked as zero are sent as zero and ignored on receipt.

## Beacon

5 bytes: the header with type 1, and nothing else.

The robot broadcasts it to `255.255.255.255`, UDP port 5669, every 200 ms from the moment it
has a network, whether or not anybody commands it. The id is the one set on the robot's
switches.

Tyr takes the sender's IP address as the robot's. It forgets a robot 3 s after it last heard
from it, a beacon or a status, and then stops sending to it.

**Two robots must not have the same id.** While Tyr hears beacons for one id from two addresses
it commands neither of them, because it cannot know which one is on the field, and logs an
error. Both then stop by their timeouts. The one that is left is commanded again 3 to 6 s after
the other one has gone silent.

## Command

44 bytes, to the robot's UDP port 5671.

| Bytes | Type | Field | |
|---|---|---|---|
| 0..5 | | header | type 2 |
| 5 | u8 | flags | bit 0 `halt`, bit 1 `charge`, bit 2 `discharge`, bit 3 `chip`; bits 4 to 7 zero |
| 6 | u8 | `kick_id` | 0: no kick. See "Kicking" |
| 7 | u8 | | zero |
| 8..12 | u32 | `session` | names the program that sends. See "Which command to obey" |
| 12..16 | u32 | `seq` | one more than in the command before, to this robot |
| 16..20 | float | `vx` | m/s, field frame |
| 20..24 | float | `vy` | m/s, field frame |
| 24..28 | float | `current_angle` | radians |
| 28..32 | float | `target_angle` | radians |
| 32..36 | float | `kick_speed` | m/s |
| 36..40 | float | `dribbler_speed` | m/s |
| 40..44 | float | `dribbler_force` | N |

**Motion.** `vx` and `vy` are the velocity the robot's centre is to have, in the frame of the
field: the frame the cameras see the robot in. `current_angle` is where the robot faces in that
frame right now, counter-clockwise from the field's +x axis, by Tyr's estimate at the moment of
sending. The robot turns the velocity into its own frame with it:

```
forward =  vx * cos(current_angle) + vy * sin(current_angle)
left    = -vx * sin(current_angle) + vy * cos(current_angle)
```

`target_angle` is where the robot is to face. The robot turns there with its own controller;
the error to correct is `target_angle - current_angle`, wrapped to -π..π. Tyr sends angles
within -π..π, but accept any finite value. Between two commands the robot can carry
`current_angle` forward with its gyroscope.

The speeds are true speeds over ground. Whatever gain the wheels need is the firmware's.
Tyr limits the length of (`vx`, `vy`) to 6 m/s by default.

**`halt`.** Stop as fast as is safe and stay stopped: wheels, dribbler off, no kick. All numbers
in a halt are zero and mean nothing. A halt still counts as a command: it keeps the session
alive, and its `charge` and `discharge` bits apply.

**Dribbler.** `dribbler_speed` is the speed of the bar's surface; positive pulls the ball in, 0
is off, negative pushes it away. A robot whose bar turns one way only takes a negative speed as
off. `dribbler_force` is the most the bar may pull on the ball with, as a limit on the motor
current. A speed with a force of 0 is off. Tyr sends at most 10 m/s and 20 N by default.

**Capacitors.** `charge`: charge the kicker's capacitors and keep them charged. `discharge`:
empty them, because people may be about to handle the robot; it wins over `charge`. Neither:
leave them as they are, neither charging nor discharging, but for no longer than 1 s after the
last command with `charge` (see "When the commands stop"). A robot that has just been switched
on has empty capacitors and keeps them empty until a command says `charge`.

Tyr sends `charge` to a robot that plays. It sends `discharge` with the halts of the referee's
HALT (also when the referee has gone silent), of an emergency stop, of a team that is switched
off and of the end of a run. It sends neither with any other halt, such as the one for a robot
that the cameras do not see for a moment.

## Which command to obey

`session` is a number that a program chooses when it starts and that differs from one start to
the next. `seq` counts the commands of that program to this robot.

The robot remembers the session and the `seq` of the last command it accepted, and when that
was. For each valid command addressed to it:

```c
bool     have_command;   // false after power-on
Command  command;        // the last accepted one
Address  reply_to;       // where it came from: IP address and UDP port
uint32_t session, seq;   // of the last accepted command
uint8_t  fired_kick_id;  // 0 after power-on. See "Kicking"
uint32_t accepted_at_ms, charge_at_ms;
bool     linked;         // a command was accepted within the last 100 ms
bool     reporting;      // a command was accepted within the last 1 s
bool     may_hold;       // a command with `charge` was accepted within the last 1 s

bool accept(const Command *c, uint32_t now_ms) {
    if (have_command && c->session == session) {
        // From whom we obey: only what is newer. Signed, so that it survives the wrap.
        if ((int32_t)(c->seq - seq) <= 0) return false;
    } else if (linked) {
        // Somebody else, while the one we obey still sends.
        return false;
    } else {
        // A new program takes over. Its kick ids start afresh.
        fired_kick_id = 0;
    }
    session = c->session;
    seq = c->seq;
    accepted_at_ms = now_ms;
    have_command = linked = reporting = true;
    if (c->flags & CHARGE) {
        charge_at_ms = now_ms;
        may_hold = true;
    }
    command = *c;
    reply_to = sender_address_and_port;
    return true;
}

// Every millisecond, or at least every 10 ms.
void timeouts(uint32_t now_ms) {
    if (linked    && now_ms - accepted_at_ms > 100)  linked = false;
    if (reporting && now_ms - accepted_at_ms > 1000) reporting = false;
    if (may_hold  && now_ms - charge_at_ms   > 1000) may_hold = false;
}
```

The three flags only rise in `accept` and only fall in `timeouts`. Do not replace them by
comparing the times where they are used: a 32-bit millisecond counter wraps after 49 days, and
a command from long ago would then count as fresh for a moment.

So:

- A copy of a command, and one that was overtaken by a newer one, is dropped. A gap in `seq`
  is nothing but a count of lost commands, and worth counting for diagnosis.
- A second program cannot take a robot away from one that is still sending. It gets the robot
  100 ms after the first one has gone silent. That is also how a restarted Tyr gets its robots
  back: it has a new session and counts from 1 again.
- The same session never goes back in `seq`, however long it was silent.
- After a restart the robot knows no session and accepts the first valid command.

## When the commands stop

| When | The robot |
|---|---|
| no command accepted for 100 ms (`linked` falls) | stops, exactly as for a `halt`: wheels, dribbler, no kick. It sets `link_lost` in its status. From now on any session is accepted. |
| no command accepted for 1 s (`reporting` falls) | stops sending status. Nobody is in control. |
| no command with `charge` accepted for 1 s (`may_hold` falls) | discharges the capacitors, whether it hears halts or nothing at all. People may pick the robot up. |

The next accepted command ends the first two states at once, and the next one with `charge` the
third.

What to do with the capacitors at any moment:

```c
if (!may_hold || (command.flags & DISCHARGE)) discharge();
else if (command.flags & CHARGE)              charge();
else                                          leave();   // neither charge nor discharge
```

Tyr sends a command every 10 to 20 ms, so 100 ms is five to ten lost in a row.

**Both timeouts are safety functions that Tyr relies on.** Where it can, Tyr stops a robot with
halts and empties it with `discharge`. But the timeouts are all there is for a program that
crashes, a network that fails, a robot that Tyr stops sending to (it lost sight of it, or two
robots have one id), every moment after the last halt of a run, and a robot that is carried
away while Tyr still sends it halts that say nothing about the capacitors.

## Kicking

A command asks for a kick with a `kick_id` other than 0, a `kick_speed` above 0, and `chip`
clear for the flat kicker or set for the chipper. `kick_speed` is the speed at which the ball is
to leave the robot: along the ground for a flat kick, along the chipper's ramp for a chip. The
rules allow 6.5 m/s, and Tyr asks for no more.

The kick is **armed**: the robot fires when the ball is at the kicker, which is when the light
barrier is interrupted. It may wait for the capacitors to hold enough for the speed.

The robot fires **once for an id**, and not again while that id is the one it fired last. Ids
repeat after 255, so remember only the last one, not all that were ever fired:

```c
// Run this while the ball interrupts the barrier. `linked` is the flag from above.
if (linked && !(command.flags & HALT) && command.kick_id != 0
        && command.kick_id != fired_kick_id && command.kick_speed > 0) {
    fire(command.flags & CHIP, command.kick_speed);
    fired_kick_id = command.kick_id;
}
```

- The commands that follow carry the same id for as long as Tyr still wants that kick. They do
  not fire again.
- `chip` and `kick_speed` are taken from the newest command at the moment of firing. They can
  change while the id stays.
- A command with `kick_id` 0, a halt, or the 100 ms timeout disarms. Nothing fires later from
  an old command.
- `fired_kick_id` is set at the moment the kicker fires, not when the kick is armed, and is
  reported in every status. It is set to 0 only when another session takes over, and after a
  restart.
- For a chip, Tyr works out `kick_speed` from the distance the ball is to fly and the angle of
  the chipper's ramp, which is a setting of Tyr's (`link.chip_angle`, 45° by default). It has
  to be the angle of the real ramp.

Tyr gives every kick it wants a new id: 1, 2, ... 255, 1, ..., leaving out 0 and the id the
robot last reported as fired. A kick that is left out of a command and asked for again within
100 ms keeps its id. From the moment the robot reports a kick, Tyr sends `kick_id` 0 for
100 ms, and then a new id if its AI still asks for a kick. That keeps a robot from kicking twice
into a ball that is just leaving, as long as its report arrives.

One case is left to the firmware: a robot that restarts right after it fired, as when the kick
makes the supply voltage dip, has forgotten `fired_kick_id`, and the commands may still carry
that id because the report was lost with the restart. A firmware that can be back on the
network within 100 ms of a restart must not fire in that time.

## Status

104 bytes, sent from the robot's port 5671 to the address and port that the last accepted
command came from. Every 10 ms, from the first accepted command until 1 s after the last one.

| Bytes | Type | Field | |
|---|---|---|---|
| 0..5 | | header | type 3 |
| 5 | u8 | flags | bit 0 `ball`, bit 1 `link_lost`; bits 2 to 7 zero |
| 6 | u8 | `kick_id` | the id of the last kick fired in this session, 0 for none |
| 7 | u8 | `kicker` | 0 idle, 1 charging, 2 charged, 3 discharging |
| 8..12 | u32 | `session` | of the last accepted command |
| 12..16 | u32 | `seq` | one more than in the status before, since the robot started |
| 16..20 | u32 | `command_seq` | `seq` of the last accepted command |
| 20 | u8 | `kicker_faults` | see below |
| 21..24 | | | zero |
| 24..28 | float | `battery` | V |
| 28..32 | float | `kicker_voltage` | V across the capacitors |
| 32..36 | float | `dribbler_force` | N that the ball pulls on the bar with |
| 36..40 | float | `temperature` | °C, of the electronics |
| 40..52 | float × 3 | `acceleration` | m/s², x, y, z |
| 52..64 | float × 3 | `angular_velocity` | rad/s about x, y, z |
| 64..84 | float × 5 | `motor_target` | rad/s asked of each motor |
| 84..104 | float × 5 | `motor_actual` | rad/s each motor turns at |

- `ball`: the light barrier at the kicker is interrupted. Tyr takes the ball as held when
  `ball` is set and `dribbler_force` is at least 1 N (a setting of Tyr's).
- `link_lost`: no command was accepted for 100 ms, and the robot has stopped for that reason.
- `kicker`: `charged` means ready to kick.
- `kicker_faults`: bit 0 the board reports a fault, named by the other bits if it can; bit 1
  invalid command; bit 2 charging timed out; bit 3 discharging is stuck; bit 4 the flat kicker
  fired and the voltage did not fall; bit 5 the same for the chipper.
- `acceleration` and `angular_velocity` are in the robot's own frame: x forward, y left, z up.
  A robot at rest reports z = 9.81.
- Motors: index 0 is the dribbler, 1 to 4 are the wheels in the firmware's own numbering.
  Tyr only plots target against actual.
- A sensor that is not there reports 0, never NaN.

Tyr uses `session` to know that the robot obeys it, and `seq` to drop a status that was
overtaken. After 100 ms without a status Tyr accepts any `seq`, so a robot that restarted and
counts from 1 again is heard at once. `command_seq` and `link_lost` are for diagnosis: Tyr
version 1 does not act on them.

## What Tyr does

- One socket per run sends the commands and receives the status datagrams. Its port is whatever
  the system gives it, which is why the robot answers to the sender's port.
- While a team is played, every robot that Tyr knows of gets a command each tick, at most 100
  a second. A robot that the cameras do not see gets a halt that leaves the capacitors alone.
- A robot reports to the program it obeys, and to nobody else. When a robot does not answer,
  Tyr cannot tell whether it hears nothing or obeys another program, and logs that.
- A command older than 100 ms is not sent; a halt goes out in its place. The same when the
  emergency stop is pressed.
- At the end of a run, and when a team is switched off, the robots get halts with `discharge`
  for 300 ms. Then Tyr is silent, and the robot's own timeouts hold.
- A team that nobody plays sends nothing, so that another program can command the robots.

## Constants

| | Value |
|---|---|
| Discovery port | UDP 5669 |
| Command port | UDP 5671 |
| Beacon period | 200 ms |
| Status period | 10 ms |
| Stop without commands | 100 ms |
| No status without commands | 1 s |
| Discharge without a command that says `charge` | 1 s |
| Tyr forgets a robot it hears nothing from | 3 s |
| Tyr arms a wanted kick again | 100 ms after the report |

## Examples

For the firmware's own tests. A command to robot 7, session `0x11223344`, `seq` `0x01020304`,
`charge` and `chip` set, `kick_id` 9, `vx` 1.25, `vy` -2, `current_angle` 0.5, `target_angle`
-1.5, `kick_speed` 4.5, `dribbler_speed` 2, `dribbler_force` 5:

```
49 4d 01 02 07 0a 09 00 44 33 22 11 04 03 02 01
00 00 a0 3f 00 00 00 c0 00 00 00 3f 00 00 c0 bf
00 00 90 40 00 00 00 40 00 00 a0 40
```

A status of robot 3, session `0x11223344`, `seq` 5, `command_seq` `0x01020304`, `ball` and
`link_lost` set, `kick_id` 9, kicker charged, faults bit 0 and bit 5, battery 24.5, kicker 180,
dribbler force 1.5, temperature 41.5, acceleration (0, 0.25, 9.81), angular velocity (0, 0, -2),
motor targets 1 to 5, motor actuals -1 to -5:

```
49 4d 01 03 03 03 09 02 44 33 22 11 05 00 00 00
04 03 02 01 21 00 00 00 00 00 c4 41 00 00 34 43
00 00 c0 3f 00 00 26 42 00 00 00 00 00 00 80 3e
c3 f5 1c 41 00 00 00 00 00 00 00 00 00 00 00 c0
00 00 80 3f 00 00 00 40 00 00 40 40 00 00 80 40
00 00 a0 40 00 00 80 bf 00 00 00 c0 00 00 40 c0
00 00 80 c0 00 00 a0 c0
```

A beacon of robot 7: `49 4d 01 01 07`.

## What changed from the ZeroMQ link

For whoever knows the old firmware.

- No TCP, no ZeroMQ, no protobuf. One fixed layout per datagram.
- One command datagram replaces the `MikonaCommand` and `RobotCommand` messages. One status
  datagram replaces the eight status topics.
- Angles are radians, not degrees. Speeds are true m/s: the factor of 1.2 that the old senders
  put on the velocity is gone.
- A kick is one speed in m/s and a `chip` bit, in place of the `shoot` and `chip` powers of 0
  to 16. Turning a speed into a pulse, with the capacitor voltage of the moment, is the
  firmware's. Tyr can still correct the speed per robot (`link.udp.kickers`) if a kicker is off.
- The beacon has the common header instead of `RBCN`.
- Not carried over, because Tyr never sent or used them: commands for single motors, a direct
  kick, motor enable, the buzzer; the switch and button states; the driver and controller
  diagnosis flags; loop timings; SSID, host name and IP. They can come back as new fields at the
  end of the status, or as a new datagram type.

## Open

- The link has no authentication, as before. Anybody on the network can command a robot that
  nobody commands.
- A kick that fires at once, without waiting for the ball, would need a flag bit. The bench tool
  in the old GUI had it; version 1 does not.
- A robot refuses a second program without telling it. A datagram that says "I obey somebody
  else" would let that program say so in its log.
- Program A arms a kick and falls silent before it hears that the robot fired it. Program B
  takes the robot over, then falls silent too, and A comes back still asking for the same kick.
  The robot has forgotten A's kick ids and fires that kick a second time, if a ball is there.
  Keeping the last fired id per session would close this; version 1 does not.
- A command does not say when it was sent. A network that holds datagrams back and then delivers
  them in order hands the robot old commands, each obeyed until the next one arrives a moment
  later, and a kick that is armed in one of them can fire. A send time in the command, which
  the robot compares with the shortest delay it has seen, would let it drop them. Version 1 does
  not have it.
