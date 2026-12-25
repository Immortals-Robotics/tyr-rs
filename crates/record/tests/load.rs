//! Measurements, not checks. Run with
//! `cargo test --release -p record --test load -- --ignored --nocapture --test-threads=1`.
#![allow(clippy::unwrap_used, clippy::print_stdout)]

use std::path::PathBuf;
use std::time::{Duration as StdDuration, Instant};

use base::Vec2;
use base::ids::TeamColor;
use base::time::{Duration, Timestamp};
use record::buffer::Buffer;
use record::reader::{Body, Reader, StreamId};
use record::recorder::{self, Room};
use record::sink::{Context, install};
use record::store::{SegmentSize, TickRecord, Writer};
use record::{Color, draw};

/// One polyline.
const DEBUG_BYTES: usize = 8 + 12 + 6250 * 8;
const PACKET_BYTES: usize = 1_000;
/// Stand-in for a world frame.
type World = [u8; 4096];

fn session_dir(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("tyr-record-{name}-{}", std::process::id()))
}

fn percentile(samples: &mut [StdDuration], percent: usize) -> StdDuration {
    samples.sort_unstable();
    samples[(samples.len() - 1) * percent / 100]
}

/// Two AIs at 100 Hz with 50 kB of debug bytes a tick, and vision at 400 packets/s with
/// a world frame for each, in real time.
#[test]
#[ignore = "takes ten seconds and measures"]
fn paced() {
    let seconds = 10;
    let dir = session_dir("paced");
    let writer = Writer::create(&dir, Timestamp::ZERO, Timestamp::ZERO, "", SegmentSize::default()).unwrap();
    let ai = Room {
        records: 64,
        record_bytes: 4096,
        debug: 32,
        debug_bytes: 256 << 10,
        states: 0,
        state_bytes: 0,
    };
    let vision =
        Room { records: 256, record_bytes: 4096, debug: 0, debug_bytes: 0, states: 0, state_bytes: 0 };
    let (recorder, [mut yellow, mut blue, mut vision]) =
        recorder::start(writer, [ai, ai, vision], || {}).unwrap();
    let start = Instant::now();
    let now = || Timestamp::from_nanos(start.elapsed().as_nanos() as i64);
    let pace = |index: u64, rate: u64| {
        let due = StdDuration::from_nanos(index * 1_000_000_000 / rate);
        std::thread::sleep(due.saturating_sub(start.elapsed()));
    };
    std::thread::scope(|scope| {
        for (producer, team) in [(&mut yellow, TeamColor::Yellow), (&mut blue, TeamColor::Blue)] {
            scope.spawn(move || {
                let mut debug = Buffer::new(DEBUG_BYTES);
                let mut costs = Vec::new();
                for index in 0..100 * seconds {
                    pace(index, 100);
                    let time = now();
                    let tick =
                        TickRecord { module: 1, team: Some(team), index, start: time, ..Default::default() };
                    debug.clear();
                    {
                        let ctx = Context { module: 1, team: Some(team), tick: index, time, mirror: false };
                        let _sink = install(&mut debug, ctx);
                        draw::polyline([Vec2::ONE; 6250], Color::RED);
                    }
                    assert_eq!(debug.as_bytes().len(), DEBUG_BYTES);
                    let before = Instant::now();
                    producer.tick(&tick, &mut debug);
                    costs.push(before.elapsed());
                }
                println!(
                    "{team} tick push: median {:?}, p99 {:?}, worst {:?}",
                    percentile(&mut costs, 50),
                    percentile(&mut costs, 99),
                    percentile(&mut costs, 100)
                );
            });
        }
        scope.spawn(|| {
            let mut costs = Vec::new();
            for index in 0..400 * seconds {
                pace(index, 400);
                let before = Instant::now();
                vision.input(0, index, now(), &[1; PACKET_BYTES]);
                costs.push(before.elapsed());
                vision.message::<World>(0, None, index, now(), &[2; 4096]);
            }
            println!(
                "packet push: median {:?}, p99 {:?}, worst {:?}",
                percentile(&mut costs, 50),
                percentile(&mut costs, 99),
                percentile(&mut costs, 100)
            );
        });
    });
    let (stats, result) = recorder.stop();
    result.unwrap();
    println!("{stats:?}\n{:.0} MB per minute", stats.bytes_written as f64 / 1e6 * 60.0 / seconds as f64);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Five minutes of the same load as fast as it goes, then what a viewer does with it.
#[test]
#[ignore = "writes 4 GB and measures"]
fn five_minutes_unpaced() {
    let dir = session_dir("unpaced");
    let mut writer =
        Writer::create(&dir, Timestamp::ZERO, Timestamp::ZERO, "", SegmentSize::default()).unwrap();
    let (debug, packet, world) = (vec![7; DEBUG_BYTES], [1; PACKET_BYTES], [2; 4096]);
    let ticks = 5 * 60 * 100;
    let time = |index: u64| Timestamp::ZERO + Duration::from_micros(index as i64 * 2500);
    let start = Instant::now();
    let mut worst = StdDuration::ZERO;
    for index in 0..ticks {
        for packet_index in index * 4..index * 4 + 4 {
            writer.input(0, packet_index, time(packet_index), &packet).unwrap();
            writer.message::<World>(0, None, packet_index, time(packet_index), &world).unwrap();
        }
        for team in TeamColor::BOTH {
            let tick = TickRecord {
                module: 1,
                team: Some(team),
                index,
                start: time(index * 4),
                ..Default::default()
            };
            let before = Instant::now();
            writer.tick(&tick, &debug).unwrap();
            worst = worst.max(before.elapsed());
        }
    }
    let bytes = ticks as f64 * (2 * DEBUG_BYTES + 4 * (PACKET_BYTES + 4096)) as f64;
    let elapsed = start.elapsed();
    println!(
        "wrote {:.1} GB in {elapsed:?}: {:.0} MB/s, worst tick {worst:?}",
        bytes / 1e9,
        bytes / 1e6 / elapsed.as_secs_f64()
    );
    writer.close();

    let start = Instant::now();
    let reader = Reader::open(&dir).unwrap();
    println!("opened {} records in {:?}", reader.records(), start.elapsed());

    let blue = StreamId::tick(1, Some(TeamColor::Blue));
    let (mut seeks, mut ats, mut sum) = (Vec::new(), Vec::new(), 0);
    for step in 0..1000 {
        let moment = time((step * 7919) % (ticks * 4));
        let before = Instant::now();
        sum += reader.seek(moment);
        seeks.push(before.elapsed());
        let before = Instant::now();
        let number = reader.at(blue, moment).unwrap();
        let Body::Tick(tick) = reader.get(number).unwrap().body else { panic!() };
        sum += tick.record.index + tick.debug[0] as u64;
        ats.push(before.elapsed());
    }
    println!("seek: median {:?}, worst {:?}", percentile(&mut seeks, 50), percentile(&mut seeks, 100));
    println!(
        "tick at a time: median {:?}, worst {:?} ({sum})",
        percentile(&mut ats, 50),
        percentile(&mut ats, 100)
    );
    std::fs::remove_dir_all(&dir).unwrap();
}
