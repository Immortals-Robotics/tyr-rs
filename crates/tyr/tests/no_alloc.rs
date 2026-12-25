//! What a real-time thread does in the shell on every tick must not allocate, nor may logging.

use base::RobotId;
use base::ids::{Module, TeamColor};
use base::msg::{Commands, Facing, Feedback, Manual, ManualOrder, WorldFrame};
use base::time::{Duration, Timestamp};
use proto::Message as _;
use record::buffer::Buffer;
use record::item::Sites;
use record::log::Level;
use record::sink::Context;
use tyr::pipeline::{
    Perception, Team, TeamInput, TeamOutput, World, perception_packet, perception_record, perception_step,
    team_record, team_step,
};
use tyr::safety::{AiTick, SharedLatch, Sources, arbitrate, check_at_link};
use tyr::shell_cfg::{Cfg, SafetyCfg};
use tyr::streams::{Operator, PERCEPTION_ROOM, Source, TEAM_ROOM};
use tyr::sync::{Slot, queue};
use tyr::ticker::Ticker;
use tyr::{clock::Clock, guard, headless, logging, session};

#[global_allocator]
static ALLOC: testkit::CountingAlloc = testkit::CountingAlloc;

#[test]
fn a_tick_of_the_shell_does_not_allocate() {
    let clock = Clock::start();
    let mut ticker = Ticker::new(Duration::from_millis(10), clock.now());
    let slot = Slot::new(WorldFrame::default());
    let (sender, receiver) = queue(4);
    let (mut seen, mut world) = (0, WorldFrame::default());
    let mut manual = Manual::default();
    manual.orders.insert(RobotId::from_index(3), ManualOrder::Hold);
    let cfg = SafetyCfg::default();
    let shared_latch = SharedLatch::default();

    testkit::assert_no_alloc(|| {
        for _ in 0..10 {
            let now = clock.now();
            ticker.schedule(now);
            slot.publish(&WorldFrame { time: now, ..WorldFrame::default() });
            assert!(slot.read(&mut seen, &mut world));
            let ai = guard::run(|| Commands { time: now, ..Commands::default() }).ok();
            let latch = shared_latch.get();
            let from = Sources {
                team: TeamColor::Yellow,
                now,
                latch,
                run: true,
                ai: ai.as_ref().map(|commands| AiTick { commands, manual: &manual }),
                manual: &manual,
                world: Some(&world),
            };
            let out = arbitrate(&from, &cfg);
            assert!(sender.push(check_at_link(&out.commands, latch, now, &cfg)));
            assert!(receiver.pop(Duration::ZERO).is_ok());
        }
    });
    assert!(world.time > Timestamp::ZERO);
}

#[test]
fn a_tick_of_the_pipeline_does_not_allocate() {
    let dir = std::env::temp_dir().join(format!("tyr-pipeline-alloc-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let cfg = Cfg::default();
    let zero = Timestamp::ZERO;
    let started = session::begin(
        &dir,
        &cfg,
        1,
        zero,
        zero,
        [PERCEPTION_ROOM, TEAM_ROOM],
        record::store::SegmentSize { bytes: 32 << 20, rows: 4096 },
    )
    .expect("a recording in the temporary directory");
    let [mut for_perception, mut for_team] = started.producers;
    let mut perception = Perception::new(Some(&for_perception));
    let mut team = Team::new(TeamColor::Blue, Some(&for_team));
    let (mut world, mut out) = (World::default(), TeamOutput::default());
    let mut jobs = jobs::Jobs::inline();
    let robots: Vec<_> = (0..11)
        .map(|i| (TeamColor::Blue, RobotId::from_index(i), base::Vec2::splat(i as f32), base::Angle::ZERO))
        .collect();
    let mut operator = Operator::playing(TeamColor::Blue);
    let feedback = Feedback { team: TeamColor::Blue, ..Feedback::default() };

    // With a recording, and then without one.
    for tick in 0..400 {
        let now = zero + Duration::from_millis(10 * tick);
        let frame = headless::vision_packet(0, tick as u32, now, &[base::Vec2::ONE], &robots).encode_to_vec();
        let recording = tick < 200;
        for_perception.wait_for_room();
        for_team.wait_for_room();
        perception_packet(
            &mut perception,
            Source::Vision,
            now,
            &frame,
            recording.then_some(&mut for_perception),
        );
        // An order that changes with every tick is recorded with every tick.
        operator.manual.time = now;
        let facing = Facing::Point { point: base::Vec2::ZERO };
        let order = ManualOrder::GoTo { target: base::Vec2::splat(tick as f32), facing };
        operator.manual.orders.insert(RobotId::from_index(3), order);
        let mut step = || {
            let step = perception_step(&mut perception, now, now, &cfg, 1, &mut jobs, &mut world);
            assert!(step.is_ok());
            perception_record(&mut perception, now, recording.then_some(&mut for_perception));
            let input = TeamInput {
                start: now,
                now,
                world: world.seen(),
                operator: &operator,
                feedback: &feedback,
                cfg: &cfg,
                config_version: 1,
            };
            team_step(&mut team, &input, &mut jobs, &mut out);
            team_record(&mut team, &input, &out, now, Some(now), recording.then_some(&mut for_team));
        };
        if tick % 200 < 2 {
            step()
        } else {
            testkit::assert_no_alloc(step)
        }
        assert!(out.commands.is_some_and(|commands| commands.robots.len() == 11));
    }
    let (stats, result) = started.recorder.stop();
    assert!(result.is_ok());
    assert_eq!((stats.records_dropped, stats.debug_dropped), (0, 0));
    // Input, world, two ticks of perception; operator, two sets of commands and a tick of the
    // team; one feedback, since it never changed; and the sites of the first tick.
    assert_eq!(stats.records_written, 200 * 8 + 1 + 3);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn logging_does_not_allocate() {
    let (log, printer) = logging::start_to(Clock::start(), Level::Info, std::io::sink()).unwrap();
    let ctx = Context { module: 4, team: None, tick: 1, time: Timestamp::ZERO, mirror: false };
    let mut buffer = Buffer::new(4096);
    {
        let _sink = record::sink::install(&mut buffer, ctx);
        record::log::warn!("role {} unfilled", 3);
        record::log::info!("role {} filled", 4);
    }
    let mut sites = Sites::default();
    sites.add(buffer.sites());

    testkit::assert_no_alloc(|| {
        for i in 0..100 {
            log.warn(format_args!("tick {i} overran"));
            log.module_lines(buffer.as_bytes(), &sites, Module::Soccer, &ctx);
        }
    });
    printer.finish();
}
