//! What a real-time thread does in the shell on every tick must not allocate, nor may logging.

use base::RobotId;
use base::ids::{Module, TeamColor};
use base::msg::{Commands, Manual, ManualOrder, WorldFrame};
use base::time::{Duration, Timestamp};
use record::buffer::Buffer;
use record::item::Sites;
use record::log::Level;
use record::sink::Context;
use tyr::safety::{AiTick, SharedLatch, Sources, arbitrate, check_at_link};
use tyr::shell_cfg::SafetyCfg;
use tyr::sync::{Slot, queue};
use tyr::ticker::Ticker;
use tyr::{clock::Clock, guard, logging};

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
