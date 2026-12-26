# The simulator

A small, fast, deterministic simulator of a Small Size League match: omnidirectional robots,
a golf ball on carpet, and the cameras above them. It came from
[Immortals-Robotics/Simulator](https://github.com/Immortals-Robotics/Simulator) at commit
`c70fd8d`, after its physics audit, and lives here so that the stack can run a match inside
its own process and inside `cargo test`.

- [`design.md`](design.md) is the specification the code is written against.
- [`physics-audit.md`](physics-audit.md) says how close the physics is to real robots, what
  was fixed and what is not modelled.
- [`calibration/`](calibration) has the measurements behind the defaults, taken from recorded
  games with `sim-logtool`.

## Crates

| Crate | What it is |
|---|---|
| `sim` | The simulation. SI units and `f64`, no I/O, no threads, no protobuf. `sim::adapter` is its face towards the stack. |
| `sim-net` | The league's protocols: conversion to and from the wire, UDP endpoints, the run loop, and a step that gives vision packets as bytes without a socket. |
| `sim-cli` | The `sim` binary: the simulator as a program on the network, a drop-in for grSim. |
| `sim-logtool` | Reads recorded league game logs and fits the vision and dynamics models to them. |

`sim` depends on `base` and `config` only. `sim-net` adds `proto`, and `sim-cli` is `sim-net`
with a command line. None of the stack's modules depends on any of them: the driver in `tyr`
does.

## In the stack's process

The simulator is SI and `f64`; the stack is millimetres and `f32` (decision 4 of the
architecture). `sim::adapter` is the one place where the two meet.

```rust
use sim::adapter::{self, Input, Link, Output, Sim};

let world = sim::World::new(sim::SimConfig::default(), sim::field::Division::A);
let mut sim = Sim::new(world, start);          // `start`: the stack time of simulation time 0
let mut out = Output::default();               // reused: its buffers keep their memory
adapter::step(&mut sim, &Input { until, commands: &commands }, &Link::default(), &mut out);
```

- **In:** the stack time to advance to, and one `base::msg::Commands` per team, in the same
  order every step. A robot on the field without a command is halted; a team that is left
  out carries on until the simulator's command timeout.
- **Out:** the camera frames that went out in the meantime, each with the time a receiver
  would have had it, the geometry when it was sent, the robots' feedback, and events (kick,
  goal, ball out, dribbler slip, collision). Feedback is the last reply of each team and
  does not get old by itself: the driver expires it as it does for the real link.
- **For scenarios and tests:** `place_ball`, `place_robot`, `remove_robot`, `truth()` and
  `geometry()`, in the stack's units, and `sim.world` for everything else in SI.
- `sim_net::datagrams::step` is the same step with the vision output as the bytes of league
  packets, for a driver that reads simulated cameras through the code that reads real ones.

A step is deterministic for a seed, and the size of the steps does not change the result.
Ten milliseconds of a match with 22 robots take about 0.3 ms.

A robot gets the same numbers from `adapter::robot_command` as from `io::convert::sim_control`
over the wire, the world then moves the same way with the same packets lost, and the packets
decode to the adapter's frames: `crates/sim-net/tests/stack.rs` holds the two paths together.
The adapter does not repeat the checks `io` runs on wire data; `adapter::camera_frame` and
`adapter::geometry` say where that shows. The adapter is also where a model of our robots' own firmware belongs
(they take a heading and turn by themselves; the league's protocol can only carry a turning
rate), which is not done yet.

## Quick start

```sh
cargo run -p sim-cli --release -- run
```

That starts Division A with 11 robots per team, 1 ms physics substeps, the
`realistic` realism preset (the measured 2026 one), a two-camera 73.3 Hz rig,
vision on the multicast group and the legacy grSim listener enabled.

```sh
# Vision to loopback, no noise, as fast as the machine allows.
cargo run -p sim-cli --release -- run --localhost --realism none --mode fast

# Lock-step: the world only advances on SimulationSyncRequest.
cargo run -p sim-cli --release -- run --mode sync

# Print the built-in defaults as a config file you can edit.
cargo run -p sim-cli -- presets > sim.toml
```

## CLI

```
sim run [--config sim.toml] [--division a|b] [--robots N]
            [--mode realtime|fast|sync] [--speed X] [--step-ms 1]
            [--realism none|realistic|go26|rc26|erforce_friendly|
                       erforce_realistic|erforce_rc2021|<file.toml>]
            [--ball-preset default|go26|rc26|erforce|tigers|grsim]
            [--robot-limits default|tigers|erforce|kiks|immortals|fast|grsim]
            [--cameras 1|2|4]
            [--seed N|random] [--vision-addr HOST:PORT] [--localhost]
            [--loopback] [--truth] [--no-legacy-grsim] [--duration SECS]
            [--log-level info]
sim presets
```

| Flag | Default | Meaning |
|---|---|---|
| `--config` | — | TOML file with the keys of `SimConfig`, all of them optional. |
| `--division` | `a` | `a` = 12 × 9 m, `b` = 9 × 6 m. |
| `--robots` | `11` | Robots per team at start, 0..=16. |
| `--mode` | `realtime` | See [Modes](#modes). |
| `--speed` | `1.0` | Real-time scaling. `0` pauses; `SimulatorControl.simulation_speed` changes it at runtime. |
| `--step-ms` | `1` | Physics substep in milliseconds. |
| `--realism` | `realistic` | Preset name or a TOML file with the `Realism` keys at the top level. |
| `--ball-preset` | `default` | Replaces the whole `[ball]` table with a named `BallParams` preset. |
| `--robot-limits` | `default` | Replaces `limits` in both teams' default robot specs with a named `RobotLimits` preset. |
| `--cameras` | `2` | Cameras to auto-place (1, 2 or 4). Clears any explicit `[[vision.cameras]]` from the config file. |
| `--seed` | `0` | RNG seed. `random` derives one from the wall clock. |
| `--vision-addr` | `224.5.23.2:10020` | Vision destination. |
| `--localhost` | off | Publish vision to `127.0.0.1` instead of the multicast group. |
| `--loopback` | off | Send multicast over the loopback interface alone, so that it does not leave this machine. |
| `--truth` | off | Also publish the ground-truth tracker stream on port 10010. |
| `--no-legacy-grsim` | off | Do not bind the legacy grSim port 20011. |
| `--duration` | — | Stop after N seconds (handy for benchmarks and CI). |
| `--log-level` | `info` | The least severe lines to print on stderr: `error`, `warn`, `info` or `debug` (`trace` is the same as `debug`). |

`sim presets` writes the full default `SimConfig` as TOML on stdout, with
every preset name and a one-line description of it in the header comment.
[`crates/sim-cli/config/example.toml`](../../crates/sim-cli/config/example.toml) is the same content, annotated
with where each measured value comes from.

Once a second the runner logs a status line:

```
INFO sim 12.35s | rtf 1.00x | substep 18.4us | robots 22 | mode realtime
```

## Ports and protocols

| Purpose | Transport | Default | Message in | Message out |
|---|---|---|---|---|
| Simulation control | UDP, bound on `0.0.0.0` | `10300` | `SimulatorCommand` or `SimulationSyncRequest` | `SimulatorResponse` / `SimulationSyncResponse` |
| Blue robot control | UDP | `10301` | `RobotControl` or `SimulationSyncRequest` | `RobotControlResponse` / `SimulationSyncResponse` |
| Yellow robot control | UDP | `10302` | same, for yellow | same |
| Legacy grSim | UDP | `20011` | `grSim_Packet` | — |
| Legacy status, blue | UDP | `30011` | — | `Robots_Status` to the sender's IP |
| Legacy status, yellow | UDP | `30012` | — | `Robots_Status` to the sender's IP |
| Vision | UDP multicast, TTL 1 | `224.5.23.2:10020` | — | `SSL_WrapperPacket` |
| Ground truth (`--truth`) | UDP multicast, TTL 1 | `224.5.23.2:10010` | — | `TrackerWrapperPacket` |

Every reply goes to the **exact source address of the datagram that caused
it**, so several clients can talk to the simulator without stealing each
other's responses. The vision port is changeable at runtime through
`SimulatorConfig.vision_port`.

Both the control port and the team ports accept a `SimulationSyncRequest` in
place of their normal message; the runner tells them apart from the protobuf
tags. On a team port the request's `robot_control` is attributed to that team;
on the control port there is no team to attribute it to, so a `robot_control`
there is answered with `UNSUPPORTED`.

### Units on the wire

| Message | Wire | Core |
|---|---|---|
| `TeleportBall`, `TeleportRobot`, `RobotControl`, `RobotSpecs` | metres, m/s, rad, rpm, degrees for `kick_angle` | same |
| `SSL_DetectionFrame` / `SSL_GeometryData` | millimetres (ball model constants in m/s²) | metres |
| `RealismConfigErForce.vision_delay`, `vision_processing_time` | nanoseconds | seconds |
| `TrackerWrapperPacket` | metres, m/s | same |
| legacy `grSim_Packet` | metres, degrees for `dir`, **rad/s** for `wheel1..4` | metres, radians, m/s |

`RobotWheelAngles` is documented **clockwise** by the protocol. The core stores
CCW mounting angles, so `sim-net` negates every angle on the way in and out.

### Errors

Responses carry `SimulatorError { code, message }` with stable codes:
`UNREADABLE`, `PARTIAL_COORD`, `VELOCITY_FORCE`, `TELEPORT_SAFELY_PARTIAL`,
`CREATE_NOPOS_ROBOT`, `INVALID_SPEC`, `INVALID_COMMAND` (a NaN or infinite
number; the previous command stays), `UNKNOWN_ROBOT`, `INVALID_STEP`,
`UNSUPPORTED`. Per-robot errors go to the owning team's socket. Unknown robot
ids in a `RobotControl` are reported but do not stop the rest of the message
from being applied.

Deviation from ER-Force, on purpose: a `TeleportRobot` with `x` and `y` but no
`orientation` is accepted (ER-Force answers `PARTIAL_COORD`). The Immortals
clients teleport that way.

### Legacy grSim mapping

| grSim field | Maps to |
|---|---|
| `isteamyellow` | team of the whole `grSim_Commands` block |
| `veltangent` / `velnormal` / `velangular` | `MoveLocalVelocity.forward` / `.left` / `.angular` |
| `kickspeedx`, `kickspeedz` | `kick_speed = hypot(x, z)`, `kick_angle = atan2(z, x)` in degrees; both ≈ 0 means no kick |
| `spinner` | dribbler at the robot's `max_speed_rpm` (10 000 if unknown), else off |
| `wheelsspeed` + `wheel1..4` | wheel velocities, rad/s → m/s with the wheel radius |
| `grSim_BallReplacement` | ball teleport, metres |
| `grSim_RobotReplacement` | robot teleport, metres and degrees; `turnon` → `present` |

**Wheel order.** grSim builds its wheels at mounting angles 60°, 135°, 225°,
300° measured CCW from forward, so `wheel1..4` are front-left, back-left,
back-right, front-right. The SSL simulation protocol orders wheels
`(front_right, back_right, back_left, front_left)` — exactly the reverse — so
`front_right = wheel4`, `back_right = wheel3`, `back_left = wheel2`,
`front_left = wheel1`.

`Robots_Status` is sent to the legacy sender's IP address on 30011 (blue) /
30012 (yellow) whenever a robot's status changes: `infrared` is the break-beam
ball contact, and `flat_kick` / `chip_kick` stay set for 10 vision frames after
a kick (grSim's 10-frame counter).

## Modes

| Mode | Behaviour |
|---|---|
| `realtime` | Accumulates wall time × `speed`, runs whole substeps, publishes due vision packets, then sleeps the remainder. The last ~0.5 ms is spin-waited because Windows timers are only millisecond-accurate. Catch-up is capped at 250 ms so a stall cannot spiral. |
| `fast` | Never sleeps. Vision is still generated on simulation time, so packets stay at the configured rate *in simulation seconds* and simply arrive sooner. |
| `sync` | The world only advances on `SimulationSyncRequest`. Each request applies `simulator_command`, applies `robot_control`, steps `sim_step` (which must be a whole number of substeps, else `INVALID_STEP`), and answers with every detection frame the step released plus the robot control response. |

In `realtime` and `fast` the free-running clock is paused while a sync request
has been seen within the last second, so a lock-step client can take over a
running simulator without racing it.

## Configuration

The config file is a `SimConfig`; see `crates/sim-cli/config/example.toml` for a fully
commented copy of the defaults. Flags override the file
(`--robots`, `--step-ms`, `--seed`, `--realism`).

A mistake in the file stops the program with the file, the line and the key: a syntax error, a
key that does not exist, a value of the wrong type, `nan` or `inf`, more than 16 robots per
team, or a camera or an outage that lacks one of its keys. A file holds at most 16 cameras, 16
`phase_offsets` and 64 outages. `inertia_z = "none"` is the same as leaving the key out.

**Config files from before the 2026-12 physics rework:**

* `velocity_gain`, `spin_retention` and `roller_radius` are gone; a file that
  still has them is refused, so delete those lines.
* The defaults of `mu_drive` and `max_wheel_force` changed to 1.2 and 8.0. A
  file copied from the old example still sets the old values and so keeps the
  old traction; delete those lines to get the new one.
* `realistic` now has a `command_delay` of 10 ms. A file copied from the old
  example sets it to 0.

Everything except the substep, the seed and the initial robot count can also be
changed at runtime over the control port:

* `SimulatorConfig.geometry` — field size, goals, boundary and penalty area.
  The collision geometry is rebuilt; the ball and the robots are **not** moved.
  The penalty area comes from `penalty_area_depth` / `penalty_area_width` when
  present, otherwise it is derived from the penalty stretch lines.
* `SimulatorConfig.robot_specs` — partial specs are allowed; only fields that
  are actually set on the wire override the current value. The ER-Force
  `RobotSpecErForce` custom message (`shoot_radius`, `dribbler_width`) is
  unpacked; unknown `custom` types are ignored. A spec for robot N of a team is
  applied to that robot *and* becomes the team default for robots created
  later; if the robot does not exist only the default changes.
* `SimulatorConfig.realism_config` — a `RealismConfigErForce` packed into
  `custom`. Unknown custom types are reported with `UNSUPPORTED` and ignored.
* `SimulatorConfig.vision_port` — moves the vision publisher.
* `SimulatorControl.simulation_speed` — real-time scaling; `0` pauses.

### Realism presets

`--realism` accepts a preset name or a path to a TOML file with the `Realism`
keys at the top level.

**`realistic` is now the measured 2026 preset, not ER-Force's numbers.** It is
fitted to ten division-A/B game logs (German Open 2026 + RoboCup 2026, 6.6 h of
play, 3.2 M detection frames, 31.4 M robot detections) — see
[`calibration/vision.md`](calibration/vision.md) §8 for the table and
§9 for the model changes the data forced. ER-Force's own presets are still
here, prefixed `erforce_`, for clients that were tuned against their simulator.

| Preset | What it is |
|---|---|
| `none` | No noise, no loss, no calibration error. |
| `realistic` | **Default.** Pooled 2026 measurement. |
| `go26` | German Open 2026 venue: no `area` on the wire, many dribbler-LED false balls, warped rather than offset cameras. |
| `rc26` | RoboCup 2026 venue: `area` reported, few false balls, a 2–2.6 cm constant offset between the cameras. |
| `erforce_friendly` (`friendly`) | ER-Force "Friendly". |
| `erforce_realistic` | ER-Force "Realistic" — what our `realistic` used to be. |
| `erforce_rc2021` (`rc2021`) | ER-Force "RC2021", glued dribbler. |

| Field | none | realistic (measured) | go26 | rc26 | erforce_realistic |
|---|---|---|---|---|---|
| `stddev_ball_p` [m] | 0 | **0.0007** | 0.0007 | 0.0007 | 0.0014 |
| `stddev_robot_p` [m] | 0 | **0.0005** | 0.0005 | 0.0005 | 0.0013 |
| `stddev_robot_phi` [rad] | 0 | **0.005** | 0.005 | 0.005 | 0.01 |
| `stddev_ball_area` [px] | 0 | **3.3** | 3.3 | 3.3 | 6.5 |
| `camera_overlap` [m] | 0.3 | **0.8** | 0.8 | 0.8 | 1.0 |
| `dribbler_ball_detections` [1/s/robot] | 0 | **0.02** | **0.06** | **0.0015** | 0.05 |
| `camera_position_error` [m] | 0 | **0.02** | 0.02 | 0.02 | 0.1 |
| `robot_command_loss` | 0 | 0.01 | 0.01 | 0.01 | 0.03 |
| `robot_response_loss` | 0 | 0.01 | 0.01 | 0.01 | 0.1 |
| `missing_ball_detections` | 0 | **0.007** | 0.007 | 0.007 | 0.05 |
| `missing_robot_detections` | 0 | **0.002** | 0.002 | 0.002 | 0.02 |
| `vision_delay` [s] | 0.035 | **0.022** | 0.022 | 0.022 | 0.035 |
| `vision_processing_time` [s] | 0.005 | **0.0073** | 0.0073 | 0.0073 | 0.010 |
| `command_delay` [s] | 0 | **0.010** (assumed) | 0.010 | 0.010 | 0 |
| `simulate_dribbling` | true | true | true | true | true |
| `object_position_offset` [m] | 0 | **0.02** | **0.005** | **0.023** | 0.02 |
| `calibration_warp_stddev` [m] | 0 | **0.012** | **0.014** | **0.009** | 0 |
| `calibration_warp_length` [m] | 3.0 | 3.0 | 3.0 | 3.0 | 3.0 |
| `calibration_orientation_offset` [rad] | 0 | **0.02** | 0.02 | 0.02 | 0 |
| `calibration_orientation_warp` [rad] | 0 | **0.02** | 0.02 | 0.02 | 0 |
| `kick_direction_stddev` [rad] | 0 | **0.044** (2.5°) | 0.044 | 0.044 | 0 |
| `chip_angle_stddev` [rad] | 0 | **0.105** (6°) | 0.105 | 0.105 | 0 |
| `kick_speed_factor_stddev` | 0 | **0.10** | 0.10 | 0.10 | 0 |

The headline of the calibration study is in the last block: **each camera's
per-frame noise is 0.4 mm, but two cameras place the same robot 20 mm apart**
(28.9 mrad in orientation). That static error — a constant per-camera offset
plus a smooth spatially varying warp — is what a team's world model actually
has to cope with, and it is two orders of magnitude larger than the white
noise. `object_position_offset` carries the constant part and
`calibration_warp_*` the varying part; both are drawn once per camera from the
seed and never change during a run.

`robot_command_loss` and `robot_response_loss` are applied by the network layer
using the world's seeded `packet_loss` stream, so a run with a fixed seed stays
reproducible. `command_delay` is the radio latency: a robot acts on a command
that long after the simulator received it. The 10 ms default is an assumption
for a 60 Hz nRF link, not a measurement; set 0 to act on the next substep. The
ER-Force `RealismConfigErForce` wire message only covers the first 17 keys; the
calibration-warp and kick keys are config-file only.

### Vision model

The camera rig and everything a camera reports live in `[vision]`; the defaults
are measured (`calibration/vision.md` §2, §8):

| Knob | Default | Why |
|---|---|---|
| `default_camera_count` | `2` | Every division-A field in the corpus used exactly two cameras; division B used one. |
| `default_camera_height` | `6.4` m | Measured 5.97–6.52 m in every log (we used to assume 4.0). |
| `default_camera_x_fraction` | `0.20` | Two-camera rigs split along x only, at ±2.4 m on a 12 m field — inside the classic ±L/4. |
| `fov_radius` | `6.6` m | Detection completeness is flat to 6.5 m from the nadir and then falls off a cliff (22 % missed at 6.75 m, 92 % at 7.25 m). The Manhattan region rule alone reaches 8.9 m, so cameras used to report objects real ones never see. `0` disables it. |
| `frame_rate` | `73.3` Hz | 73.11–73.29 Hz on all 19 streams. |
| `camera_phase` / `phase_offsets` | `locked`, all 0 | Real rigs are either hardware-locked with per-camera offsets up to 5.8 ms (RoboCup 2026) or free-running with a uniform phase, σ = T/√12 = 3.94 ms (German Open). |
| `geometry_every_n_frames` | `73` | 1.00 s, the German Open cadence (RoboCup 2026 used 1.50 s ⇒ 110). |
| `area_at_nadir_px` | `63.0` px | Measured mean blob area of a ball on the floor. |
| `focal_length_px` | `1420` | The real calibrated focal length; with `PIXEL_PER_AREA = 1` the reported `area` is simply the blob's pixel area. |
| `report_area` | `true` | The German Open reported **no** `area` on any of its 941 367 ball detections. Set `false` to exercise that path. |
| `report_ball_z` | `false` | 0 of 1 820 478 real ball detections carried `z`. |
| `spurious_ball_forward` / `_lateral_stddev` / `_area_px` | `0.13` m / `0.07` m / `32` px | False "dribbler balls" sit on the robot's **centreline** 0.12–0.14 m ahead of its centre (an IR break beam firing into the camera), and are 2.6× smaller than a real ball. |
| `robot_confidence_mean` / `ball_confidence_mean` / `confidence_stddev` | `0.9` / `0.9` / `0.05` | Real confidences average 0.896 and 0.913; we used to emit a constant 1.0. |
| `duplicate_robot_rate` | `3e-5` | 932 duplicate ids in 31.4 M detections. Rare, but a consumer that assumes uniqueness per frame breaks on real logs. |
| `outages` | none | Nine of ten games contain a 303–421 s vision outage. Script one with `[[vision.outages]] start = …, duration = …`; frame numbers keep counting through it and geometry is re-sent on the first frame after. |

Two consequences worth knowing as a client:

* **One `SSL_WrapperPacket` per camera capture, not per rig.** Each camera has
  its own capture instant (that is the point of `camera_phase`), so packets
  from different cameras carry different `t_capture`. The geometry packet rides
  on camera 0's packets.
* **The ball `area` model has no horizontal distance term.** Measured `area` is
  flat to ±8 % from the nadir out to 5 m, where a pinhole 1/d² predicts a 37 %
  fall — a flat sensor's obliquity nearly cancels the range term. Height still
  scales it, slightly steeper than an ideal pinhole, which is what the logs
  show.

The advertised ball model is the simulated one with one translation: the wire's
`SSL_BallModelStraightTwoPhase` has a single constant rolling deceleration,
while the core rolls with a speed-dependent one, so the geometry packet carries
`acc_roll - roll_speed_coefficient * advertise_roll_speed`
(`BallParams::advertised_acc_roll()`, −0.2875 m/s² by default) together with
`k_switch` and the first-hop chip damping factors.

### Determinism

`--seed N` (default `0`) seeds every random stream. Same seed plus same inputs
produce identical output, including packet loss. `--seed random` opts out.

## Clients

**The stack in this repository** reaches the simulator in two ways. Over UDP it is a simulator
like any other: `io::convert::sim_control` sends `RobotControl` to 10301 and 10302 and the
cameras' packets come from the vision address. In the same process there are no sockets: see
[In the stack's process](#in-the-stacks-process).

**Dribbler speed is in rpm.** The simulator reads `dribbler_speed` as rpm, as the protocol
defines it, and does not convert other units. Holding strength grows linearly up to full at
`dribbler.max_speed_rpm` (10 000), so a client that sends a small number such as a surface
speed in m/s gets almost no dribbler. (The legacy grSim `spinner` is on/off and means full
speed.) TyrSharp sends about 2 and C++ Tyr up to 16, so neither holds the ball.

**TyrSharp and C++ Tyr** speak the same protocols. For C++ Tyr:

```
network.blue_robot_simulation_address   = 127.0.0.1:10301
network.yellow_robot_simulation_address = 127.0.0.1:10302
network.grsim_address                   = 127.0.0.1:20011
network.vision_address                  = 224.5.23.2:10020
```

Its `grsim.cpp` sends the legacy `grSim_Packet` to 20011; run without `--no-legacy-grsim` (the
default) to keep that path working. It teleports robots with `x`/`y` and `by_force` but no
orientation, which is accepted here.

If the clients run on the same machine, start the simulator with `--localhost` so vision goes
to `127.0.0.1:10020` instead of the multicast group, and point the clients' vision address
there too. Or keep the multicast group and add `--loopback`: clients that join the group on
the loopback interface too, as our stack does, hear it, and the rest of the network does not.
Otherwise leave the multicast default; TTL is 1, so traffic stays on the local link.

## Building and testing

Nothing but the Rust toolchain: the protocol bindings are the committed code of the `proto`
crate.

```sh
cargo test -p sim -p sim-net -p sim-cli
cargo bench -p sim                 # the cost of a step
```

- `crates/sim/tests/` and the unit tests in `crates/sim/src/` are the physics and the vision
  model. `crates/sim/tests/adapter.rs` is the stack's side.
- `crates/sim-net/tests/` covers protobuf round trips for every message, the conversions
  (units, wheel-angle negation, spec merging, realism unpacking, the vision packet and the
  advertised ball model), the legacy grSim mapping, end-to-end UDP against a running
  simulator (`live.rs`), and the in-process step against the wire (`stack.rs`).
- `sim-logtool` has tests for its command line and its JSON writer only. The check of the
  analysis is that it gives the same output as before on the same well-formed log. On a
  damaged one it differs, because it now reads through the stack's log reader and validating
  decoders: a message that fails validation (a referee packet with a command the protocol does
  not have, for one) is counted as a decode error and left out, and a log that ends inside a
  message is read up to there.

## What is still as it came

The move changed names, formatting and the protobuf types, not the physics or the protocol
handling: on the same inputs the `sim` binary sends the same replies and the same detection
packets, byte for byte, as the old `ssl-sim` did. The geometry packet is the one exception.
It now carries five fields the old bindings did not have (centre circle radius, line
thickness, goal height, ball radius, boundary width at the goal line), so it is 17 bytes
longer.

The simulator uses what the stack has for settings (`#[derive(Config)]`), random numbers
(`base::rng`) and errors (plain enums); the runner logs through a function it is handed, and
the two binaries parse their own command lines. Not yet as the rest of the workspace:

- **Its own ids and field.** `sim::Team`, `sim::RobotId` and `sim::FieldGeometry` exist beside
  those of `base`; the adapter converts.
- **Allocation.** A step allocates: robots live in a map and camera frames in vectors.
- **Doc comments.** The core writes units in square brackets (`[m]`, `[s]`), which rustdoc
  reads as links and warns about, some 130 times in `sim` and `sim-logtool`.
- **Maths functions.** The simulator calls `f64::sin` and friends directly, so its results
  are the same on one platform and not bit for bit across platforms.

Not moved: the viewer (`ssl-sim-viewer`), which `tyr-gui` replaces, and the two JSON files of
raw calibration output (4.6 MB), which are still in the Simulator repository.

## Known problems

Found while moving, present before, not fixed here:

1. `sim run --duration` with a negative number or NaN panics instead of reporting an error
   (`crates/sim-cli/src/main.rs`).
2. Requests are decoded with plain prost, so a `RobotCommand` without its required `id`
   drives robot 0, and an empty packet is a valid request (`crates/sim-net/src/runner.rs`).
   `proto` has checking decoders for what the stack receives, not yet for what the simulator
   receives.
3. Robot control inside a `SimulationSyncRequest` never has `robot_command_loss` or
   `robot_response_loss` applied (`crates/sim-net/src/sync.rs`).
4. `SimulatorConfig.geometry` ignores the newer optional fields (centre circle radius, line
   thickness, goal height) unless lines and arcs are sent as well
   (`crates/sim-net/src/convert.rs`, `field_from_geometry`).
5. A legacy grSim robot id above 255 is clamped to 255 instead of refused.
6. `sim-logtool` panics on a NaN in a log, and on a tracker `uuid` with a non-ASCII character
   at byte 8.
7. The vendored `ssl_simulation_custom_erforce_realism.proto` has two fields upstream lacks
   (16 `object_position_offset`, 17 `missing_robot_detections`); see `crates/proto/proto/SOURCES.md`.
