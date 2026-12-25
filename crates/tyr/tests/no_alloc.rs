//! What a real-time thread does in the shell on every tick must not allocate.

use base::RobotId;
use base::ids::TeamColor;
use base::msg::{Commands, Manual, ManualOrder, WorldFrame};
use base::time::{Duration, Timestamp};
use tyr::safety::{AiTick, SharedLatch, Sources, arbitrate, check_at_link};
use tyr::shell_cfg::SafetyCfg;
use tyr::sync::{Slot, queue};
use tyr::ticker::Ticker;
use tyr::{clock::Clock, guard};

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
