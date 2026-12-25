//! A tick does not allocate, also when it logs and draws.

use std::slice;

use base::msg::raw::{Command, Referee};
use base::msg::{BallState, TickInfo};
use base::{Duration, Module, TeamColor, Timestamp, Vec3};
use record::buffer::Buffer;
use record::item::{Body, decode};
use record::sink::{Context, install};
use referee::{Input, Output, RefereeCfg, State, tick};

#[global_allocator]
static ALLOC: testkit::CountingAlloc = testkit::CountingAlloc;

#[test]
fn a_match_without_an_allocation() {
    let team = TeamColor::Blue;
    let commands = [
        Command::Halt,
        Command::Stop,
        Command::PrepareKickoff { team },
        Command::NormalStart,
        Command::Stop,
        Command::FreeKick { team },
        Command::Stop,
        // Without a place: a warning.
        Command::BallPlacement { team },
        Command::PreparePenalty { team },
        Command::NormalStart,
        Command::Goal { team },
        Command::ForceStart,
    ];
    let (cfg, mut state, mut out) = (RefereeCfg::default(), State::default(), Output::default());
    let mut buffer = Buffer::new(1 << 16);
    let ctx =
        Context { module: Module::Referee as u8, team: None, tick: 0, time: Timestamp::ZERO, mirror: false };
    let period = Duration::from_millis(10);

    testkit::assert_no_alloc(|| {
        let _installed = install(&mut buffer, ctx);
        let mut info = TickInfo { index: 0, time: Timestamp::from_nanos(1_000_000_000), dt: period };
        for (counter, command) in (0..).zip(commands) {
            for step in 0..100 {
                let packet = Referee {
                    arrival: info.time,
                    command,
                    command_counter: counter,
                    action_time_left: Some(period * (50 - step)),
                    ..Default::default()
                };
                // The ball rolls on, so every kick is taken.
                let position = Vec3::new(info.index as f32 * 10.0, 0.0, 0.0);
                let ball = Some(BallState { position, last_seen: info.time, ..Default::default() });
                tick(
                    &mut state,
                    &Input { tick: info, packets: slice::from_ref(&packet), ball },
                    &cfg,
                    &mut out,
                );
                info.index += 1;
                info.time += period;
            }
        }
        // The game controller goes silent.
        info.time += Duration::from_secs(2);
        tick(&mut state, &Input { tick: info, packets: &[], ball: None }, &cfg, &mut out);
    });

    let (mut lines, mut draws) = (0, 0);
    for item in decode(buffer.as_bytes()) {
        match item.body {
            Body::Log { .. } => lines += 1,
            Body::Draw { .. } => draws += 1,
            _ => {}
        }
    }
    assert!(lines >= 2 * commands.len() && draws > 0, "{lines} lines, {draws} draws");
    assert_eq!(buffer.dropped(), Default::default());
}
