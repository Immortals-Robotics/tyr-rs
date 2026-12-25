//! Handing data to the recorder never allocates, whether there is room or not.
#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use base::Vec2;
use base::time::Timestamp;
use record::buffer::Buffer;
use record::recorder::{self, Room};
use record::sink::{Context, install};
use record::store::{SegmentSize, TickRecord, Writer};
use record::{Color, draw};

struct Counting;

thread_local! {
    static COUNT: Cell<u64> = const { Cell::new(0) };
}

// SAFETY: forwards to the system allocator; the counter is a plain thread-local cell without
// a destructor, so touching it here does not allocate.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        COUNT.set(COUNT.get() + 1);
        // SAFETY: the caller's contract is passed on unchanged.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: as above.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

#[test]
fn producers_do_not_allocate() {
    let dir = std::env::temp_dir().join(format!("tyr-record-alloc-{}", std::process::id()));
    let writer = Writer::create(
        &dir,
        Timestamp::ZERO,
        Timestamp::ZERO,
        "",
        SegmentSize { bytes: 1 << 20, rows: 1024 },
    )
    .unwrap();
    let room = Room { records: 8, record_bytes: 256, debug: 2, debug_bytes: 4096, states: 0, state_bytes: 0 };
    let (recorder, [mut producer]) = recorder::start(writer, [room], || {}).unwrap();
    let mut buffer = Buffer::new(4096);
    let before = COUNT.get();
    for i in 0..2000 {
        let time = Timestamp::from_nanos(i as i64);
        producer.input(0, i, time, &[1; 200]);
        producer.message(1, None, i, time, &[i; 16]);
        buffer.clear();
        buffer.session = i as u32;
        {
            let ctx = Context { module: 1, team: None, tick: i, time, mirror: false };
            let _sink = install(&mut buffer, ctx);
            draw::polyline([Vec2::ONE; 500], Color::RED);
        }
        producer.tick(&TickRecord { index: i, start: time, ..TickRecord::default() }, &mut buffer);
    }
    assert_eq!(COUNT.get(), before);
    let (stats, result) = recorder.stop();
    result.unwrap();
    assert!(stats.records_dropped > 0 && stats.records_written > 0, "both paths ran: {stats:?}");
    std::fs::remove_dir_all(&dir).unwrap();
}
