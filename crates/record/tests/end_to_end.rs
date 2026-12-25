//! One tick from emit to disk and back: the two halves of the crate fit together.

use std::path::PathBuf;

use base::msg::{BallState, WorldFrame};
use base::{Duration, Module, TeamColor, Timestamp, Vec2, Vec3};
use record::buffer::Buffer;
use record::item::{Body as ItemBody, Level, PlotValue, Shape, decode};
use record::reader::{Body, Reader, State, StreamId};
use record::recorder::{self, Room};
use record::schema::Value;
use record::sink::{Context, install};
use record::store::{SegmentSize, TickRecord, Writer};
use record::{Color, draw, log, plot};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("tyr-record-e2e-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

#[test]
fn a_tick_goes_from_emit_to_disk_and_back() {
    let dir = temp_dir("tick");
    let soccer = Module::Soccer as u8;
    let team = Some(TeamColor::Blue);
    let start = Timestamp::from_nanos(5_000_000_000);

    let writer = Writer::create(&dir, start, start, "end-to-end test", SegmentSize::default()).unwrap();
    let room =
        Room { records: 16, record_bytes: 4096, debug: 4, debug_bytes: 1 << 16, states: 0, state_bytes: 0 };
    let (recorder, [mut producer]) = recorder::start(writer, [room], || {}).unwrap();

    // Perception publishes a world frame.
    let mut world = WorldFrame { id: 41, time: start, ..Default::default() };
    world.ball = Some(BallState { position: Vec3::new(100.0, 200.0, 0.0), ..Default::default() });
    producer.message(Module::Vision as u8, None, world.id, start, &world);

    // The AI ticks on it. Blue defends +x here, so the AI sees the world turned and its draws
    // are turned back.
    let mut buffer = Buffer::new(1 << 16);
    {
        let ctx = Context { module: soccer, team, tick: 7, time: start, mirror: true };
        let _sink = install(&mut buffer, ctx);
        draw::circle(Vec2::new(-100.0, -200.0), 40.0, Color::RED);
        plot!("ball speed", 1234.5_f32);
        log::warn!("required role unfilled: {}", "goalie");
        log::trace!("off by default: {}", 1);
    }
    let tick = TickRecord {
        module: soccer,
        team,
        index: 7,
        start,
        end: start + Duration::from_millis(2),
        time: start,
        dt: Duration::from_millis(10),
        world: Some(world.id),
        ..Default::default()
    };
    producer.tick(&tick, &mut buffer);

    let (stats, result) = recorder.stop();
    result.unwrap();
    assert_eq!((stats.records_dropped, stats.debug_dropped), (0, 0));

    // A viewer in another process would do exactly this.
    let reader = Reader::open(&dir).unwrap();
    assert_eq!(reader.state(), State::Closed);

    let number = reader.with_key(StreamId::tick(soccer, team), 7).expect("the tick is indexed");
    let entry = reader.get(number).unwrap();
    let Body::Tick(stored) = entry.body else { panic!("not a tick") };
    assert_eq!(stored.record, tick);
    assert!(!stored.debug_lost && !stored.debug_cut);

    let items: Vec<_> = decode(stored.debug).map(|item| item.body).collect();
    let circle = items.iter().find_map(|body| match body {
        ItemBody::Draw { shape: Shape::Circle { center, radius, .. }, .. } => Some((*center, *radius)),
        _ => None,
    });
    assert_eq!(circle, Some((Vec2::new(100.0, 200.0), 40.0)), "drawn in world coordinates");
    assert!(
        items
            .iter()
            .any(|body| matches!(body, ItemBody::Plot { value: PlotValue::Number(v), .. } if *v == 1234.5))
    );
    let logs: Vec<_> = items
        .iter()
        .filter_map(|body| match body {
            ItemBody::Log { level, text } => Some((*level, *text)),
            _ => None,
        })
        .collect();
    assert_eq!(logs, [(Level::Warn, "required role unfilled: goalie")], "trace is off until enabled");

    let names: Vec<_> = decode(stored.debug)
        .map(|item| reader.sites().get(item.site).expect("the site was recorded"))
        .map(|site| (site.name, site.file))
        .collect();
    let file = "crates/record/tests/end_to_end.rs";
    assert_eq!(names, [("circle", file), ("ball speed", file), ("required role unfilled: {}", file)]);
    let switches = reader.sites().iter().filter(|(_, site)| site.name == "off by default: {}");
    assert_eq!(switches.count(), 1, "a viewer can offer what is off");

    // The world frame the tick names, as its Rust type and without it.
    let ty = reader.type_of::<WorldFrame>().expect("the schema was recorded").number;
    let number = reader.with_key(StreamId::message(Module::Vision as u8, None, ty), 41).unwrap();
    let entry = reader.get(number).unwrap();
    let Body::Message(message) = entry.body else { panic!("not a message") };
    assert_eq!(message.read::<WorldFrame>().unwrap(), world);
    let dynamic = message.decode().unwrap();
    let Some(Value::Option(Some(ball))) = dynamic.field("ball") else { panic!("no ball: {dynamic:?}") };
    let x = ball.field("position").and_then(|position| position.field("x"));
    assert_eq!(x, Some(&Value::F32(100.0)));

    drop(reader);
    std::fs::remove_dir_all(&dir).unwrap();
}
