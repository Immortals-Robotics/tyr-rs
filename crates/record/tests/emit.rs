//! Emitting debug data through the thread-local sink and decoding it again.

// The counting allocator below needs it.
#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::fmt;

use base::{Angle, RobotId, TeamColor, Timestamp, Vec2, Vec3};
use record::buffer::{Buffer, Dropped, Filter, Override};
use record::draw::{self, Align};
use record::item::{
    Body, Item, Level, PlotValue, Shape, Site, SiteKind, Sites, decode, decode_at, decode_with_offsets,
};
use record::sink::{Context, install};
use record::{Color, Style, layer, log, plot};

struct Counting;
thread_local! {
    static ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
}
// SAFETY: forwards to the system allocator; the counter is a plain `Cell`.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.set(ALLOCATIONS.get() + 1);
        // SAFETY: the caller upholds the contract of `alloc`.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` came from `System.alloc` above.
        unsafe { System.dealloc(ptr, layout) }
    }
}
#[global_allocator]
static ALLOCATOR: Counting = Counting;

const CTX: Context = Context {
    module: 1,
    team: Some(TeamColor::Blue),
    tick: 7,
    time: Timestamp::from_nanos(12_500_000_000),
    mirror: false,
};

fn emit_into(buffer: &mut Buffer, ctx: Context, emit: impl FnOnce()) {
    let _guard = install(buffer, ctx);
    emit();
}

fn emitted(emit: impl FnOnce()) -> Buffer {
    let mut buffer = Buffer::new(1 << 16);
    emit_into(&mut buffer, CTX, emit);
    buffer
}

fn bodies(buffer: &Buffer) -> Vec<Body<'_>> {
    decode(buffer.as_bytes()).map(|item| item.body).collect()
}

/// In the order they were described.
fn sites(buffer: &Buffer) -> Vec<(u32, Site<'_>)> {
    decode(buffer.sites())
        .filter_map(|item| if let Body::Site(site) = item.body { Some((item.site, site)) } else { None })
        .collect()
}

fn shapes(buffer: &Buffer) -> Vec<Shape<'_>> {
    let shape = |body| if let Body::Draw { shape, .. } = body { Some(shape) } else { None };
    bodies(buffer).into_iter().filter_map(shape).collect()
}

fn v(x: f32, y: f32) -> Vec2 {
    Vec2::new(x, y)
}

fn id(index: usize) -> RobotId {
    RobotId::from_index(index)
}

/// One of every shape except the polyline.
fn draw_all() {
    let quarter = Angle::QUARTER_TURN;
    draw::point(v(1.0, 2.0), Color::RED);
    draw::segment(v(1.0, 2.0), v(3.0, 4.0), Color::RED);
    draw::line(v(1.0, 2.0), quarter, Color::RED);
    draw::circle(v(1.0, 2.0), 5.0, Color::RED);
    draw::arc(v(1.0, 2.0), 5.0, Angle::ZERO, quarter, Color::RED);
    draw::rectangle(v(1.0, 4.0), v(3.0, 2.0), Color::RED);
    draw::triangle(v(1.0, 2.0), v(3.0, 4.0), v(5.0, 7.0), Color::RED);
    draw::arrow(v(1.0, 2.0), v(3.0, 4.0), Color::RED);
    draw::text(v(1.0, 2.0), 100.0, Align::BottomLeft, Color::RED, format_args!("é {}", 5));
    draw::robot(v(1.0, 2.0), 90.0, quarter, id(15), Color::RED);
    draw::robot(v(1.0, 2.0), 90.0, None, None, Color::RED);
}

#[test]
fn every_shape_round_trips() {
    let quarter = Angle::QUARTER_TURN;
    let at = v(1.0, 2.0);
    let (from, to) = (at, v(3.0, 4.0));
    let buffer = emitted(draw_all);
    assert_eq!(
        shapes(&buffer),
        [
            Shape::Point { at },
            Shape::Segment { from, to },
            Shape::Line { through: at, direction: quarter },
            Shape::Circle { center: at, radius: 5.0 },
            Shape::Arc { center: at, radius: 5.0, start: Angle::ZERO, end: quarter },
            Shape::Rectangle { min: at, max: to },
            Shape::Triangle { corners: [at, to, v(5.0, 7.0)] },
            Shape::Arrow { from, to },
            Shape::Text { at, size: 100.0, align: Align::BottomLeft, text: "é 5" },
            Shape::Robot { at, radius: 90.0, heading: Some(quarter), id: Some(id(15)) },
            Shape::Robot { at, radius: 90.0, heading: None, id: None },
        ]
    );

    let points = [v(1.0, 2.0), v(3.0, 4.0), v(-5.0, 0.5)];
    let buffer = emitted(|| {
        draw::polyline(points, Color::RED);
        draw::polyline([], Color::RED);
    });
    let [Shape::Polyline(line), Shape::Polyline(empty)] = shapes(&buffer)[..] else { panic!() };
    assert_eq!((line.len(), line.iter().collect::<Vec<_>>()), (3, points.to_vec()));
    assert!(empty.is_empty());
}

#[test]
fn a_mirrored_module_draws_in_world_coordinates() {
    let ctx = Context { mirror: true, ..CTX };
    let mut buffer = Buffer::new(1 << 16);
    emit_into(&mut buffer, ctx, draw_all);
    let quarter = Angle::QUARTER_TURN;
    let at = v(-1.0, -2.0);
    let (from, to) = (at, v(-3.0, -4.0));
    assert_eq!(
        shapes(&buffer),
        [
            Shape::Point { at },
            Shape::Segment { from, to },
            Shape::Line { through: at, direction: -quarter },
            Shape::Circle { center: at, radius: 5.0 },
            Shape::Arc { center: at, radius: 5.0, start: Angle::HALF_TURN, end: -quarter },
            Shape::Rectangle { min: to, max: at },
            Shape::Triangle { corners: [at, to, v(-5.0, -7.0)] },
            Shape::Arrow { from, to },
            Shape::Text { at, size: 100.0, align: Align::TopRight, text: "é 5" },
            Shape::Robot { at, radius: 90.0, heading: Some(-quarter), id: Some(id(15)) },
            Shape::Robot { at, radius: 90.0, heading: None, id: None },
        ]
    );

    buffer.clear();
    emit_into(&mut buffer, ctx, || {
        draw::polyline([v(1.0, 2.0), v(3.0, 4.0)], Color::RED);
        plot!("speed", v(1.0, 2.0));
    });
    let bodies = bodies(&buffer);
    let Body::Draw { shape: Shape::Polyline(line), .. } = bodies[0] else { panic!() };
    assert_eq!(line.iter().collect::<Vec<_>>(), [v(-1.0, -2.0), v(-3.0, -4.0)]);
    assert_eq!(bodies[1], Body::Plot { index: None, value: PlotValue::Vec2(v(1.0, 2.0)) }, "plots stay");
}

/// TyrSharp's default `Options` has neither fill nor thickness, and its renderer then paints
/// no circle, arc, rectangle or triangle at all.
#[test]
fn the_shortest_call_is_visible() {
    let styles = |buffer: &Buffer| -> Vec<Style> {
        let style = |body| if let Body::Draw { style, .. } = body { Some(style) } else { None };
        bodies(buffer).into_iter().filter_map(style).collect()
    };
    for style in styles(&emitted(draw_all)) {
        let stroked = style.width > 0.0 && style.stroke == Color::RED;
        assert!(stroked || style.fill == Color::RED, "{style:?}");
    }

    let custom = Style { fill: Color::BLUE.with_alpha(0.5), stroke: Color::WHITE, width: 3.0 };
    let buffer = emitted(|| {
        draw::circle(Vec2::ZERO, 1.0, custom);
        draw::circle(Vec2::ZERO, 1.0, Style::filled(Color::BLUE));
        // A segment has no inside to fill.
        draw::segment(Vec2::ZERO, Vec2::X, Style::filled(Color::BLUE));
    });
    assert_eq!(styles(&buffer), [custom, Style::filled(Color::BLUE), Color::BLUE.into()]);
}

#[test]
fn plots_carry_a_name_an_index_and_a_value() {
    let buffer = emitted(|| {
        plot!("fps", 100.0_f32);
        plot!("speed"[3], v(1.0, 2.0));
        plot!("gyro"[usize::MAX], Vec3::new(1.0, 2.0, 3.0));
        plot!("goaling", true);
    });
    assert_eq!(
        bodies(&buffer),
        [
            Body::Plot { index: None, value: PlotValue::Number(100.0) },
            Body::Plot { index: Some(3), value: PlotValue::Vec2(v(1.0, 2.0)) },
            Body::Plot { index: Some(0xfffe), value: PlotValue::Vec3(Vec3::new(1.0, 2.0, 3.0)) },
            Body::Plot { index: None, value: PlotValue::Number(1.0) },
        ]
    );
    let names: Vec<_> = sites(&buffer).iter().map(|(_, site)| (site.kind, site.name)).collect();
    assert_eq!(names, ["fps", "speed", "gyro", "goaling"].map(|name| (SiteKind::Plot, name)));
}

#[test]
fn a_site_is_described_once_at_the_callers_line() {
    let (first, line) = (|| draw::circle(Vec2::ZERO, 1.0, Color::RED), line!());
    let emit = || {
        first();
        first();
        log::info!("hello"); // four lines below `line`
    };
    let mut buffer = emitted(emit);
    let found = sites(&buffer);
    assert_eq!(found.len(), 2);
    let (draw_id, draw_site) = found[0];
    assert_eq!((draw_site.kind, draw_site.name), (SiteKind::Draw, "circle"));
    assert_eq!((draw_site.file, draw_site.line), ("crates/record/tests/emit.rs", line));
    assert_eq!((found[1].1.kind, found[1].1.line), (SiteKind::Log(Level::Info), line + 4));
    let order: Vec<_> = decode(buffer.as_bytes()).map(|item| item.site).collect();
    assert_eq!(order, [draw_id, draw_id, found[1].0]);

    let (items, descriptions) = (buffer.as_bytes().to_vec(), buffer.sites().to_vec());
    buffer.clear();
    assert_eq!(buffer.sites(), descriptions, "nobody took them yet");
    buffer.forget_sites();
    emit_into(&mut buffer, CTX, emit);
    assert_eq!((buffer.as_bytes(), buffer.sites()), (&items[..], &[][..]), "the next tick has only items");

    buffer.session += 1;
    emit_into(&mut buffer, CTX, emit);
    assert_eq!(buffer.sites(), descriptions, "a new recording needs them again");
    // As a reloaded library, which has its own thread-local too.
    let other_thread = std::thread::scope(|scope| scope.spawn(|| emitted(emit)).join().unwrap());
    assert_eq!(other_thread.sites(), descriptions);
}

#[test]
fn a_description_without_room_costs_no_item_and_is_tried_again() {
    let mark = || draw::circle(Vec2::ZERO, 1.0, Color::RED);
    let mut buffer = Buffer::new(1 << 16);
    let mut size = 0;
    // Until nobody taking them has filled the room for descriptions.
    loop {
        buffer.clear();
        buffer.session += 1;
        emit_into(&mut buffer, CTX, mark);
        assert_eq!((shapes(&buffer).len(), buffer.dropped()), (1, Dropped::default()));
        if buffer.sites().len() == size {
            break;
        }
        size = buffer.sites().len();
    }
    buffer.forget_sites();
    emit_into(&mut buffer, CTX, mark);
    assert_eq!(sites(&buffer).len(), 1);
}

#[test]
fn a_site_table_keeps_the_last_description() {
    let bytes = |line: u8| {
        let mut bytes = vec![1, 1, 8 + 6 + 4, 0, 7, 0, 0, 0, line, 0, 0, 0, 9, 0, 6, 0];
        bytes.extend_from_slice(b"circlea.rs");
        bytes
    };
    let mut table = Sites::default();
    table.add(&bytes(1));
    table.add(&bytes(2));
    table.add(&bytes(3)[..20]);
    let site = Site { kind: SiteKind::Draw, name: "circle", file: "a.rs", line: 2, column: 9 };
    assert_eq!((table.get(7), table.get(8)), (Some(site), None));
    assert_eq!(table.iter().collect::<Vec<_>>(), [(7, site)]);
}

/// What each item is and the name of its site.
fn named(buffer: &Buffer) -> Vec<(SiteKind, String)> {
    let sites = sites(buffer);
    let name = |item: Item<'_>| {
        let (_, site) = sites.iter().find(|(id, _)| *id == item.site).expect("a description");
        (site.kind, site.name.to_owned())
    };
    decode(buffer.as_bytes()).map(name).collect()
}

#[test]
fn calls_that_share_a_location_are_their_own_sites() {
    macro_rules! checked {
        ($ok:expr) => {
            log::trace!("checking");
            if !$ok {
                log::error!("check failed");
            }
        };
    }
    macro_rules! mark {
        ($at:expr) => {
            log::debug!("marking {:?}", $at);
            draw::circle($at, 50.0, Color::RED);
            draw::point($at, Color::RED);
        };
    }
    macro_rules! pid {
        ($p:expr, $i:expr, $d:expr) => {
            plot!("p", $p);
            plot!("i", $i);
            plot!("d", $d);
        };
    }
    #[track_caller]
    fn show_target(at: Vec2) {
        plot!("target x", at.x);
        plot!("target y", at.y);
    }
    let emit = || {
        checked!(false);
        mark!(Vec2::ZERO);
        pid!(1.0, 2.0, 3.0);
        show_target(Vec2::ONE);
    };
    // Twice in one install, so that the thread's table answers too.
    let buffer = emitted(|| (0..2).for_each(|_| emit()));
    let expected = [
        (SiteKind::Log(Level::Error), "check failed"),
        (SiteKind::Draw, "circle"),
        (SiteKind::Draw, "point"),
        (SiteKind::Plot, "p"),
        (SiteKind::Plot, "i"),
        (SiteKind::Plot, "d"),
        (SiteKind::Plot, "target x"),
        (SiteKind::Plot, "target y"),
    ]
    .map(|(kind, name)| (kind, name.to_owned()));
    assert_eq!(named(&buffer), [expected.clone(), expected].concat());
}

#[test]
fn a_site_is_known_by_its_name_and_not_by_its_line() {
    let buffer = emitted(|| {
        draw::circle(Vec2::ZERO, 1.0, Color::RED);
        log::info!("robot {} lost", 1);

        draw::circle(Vec2::ZERO, 2.0, Color::RED);
        log::info!("robot {} lost", 2);
        log::warn!("robot {} lost", 3);
    });
    let [(circle, _), (lost, _), (circle_2, _), (lost_2, _), (warning, _)] = sites(&buffer)[..] else {
        panic!()
    };
    assert_eq!((circle, lost), (circle_2, lost_2));
    assert_ne!(lost, warning);
}

#[test]
fn layers_are_part_of_the_names_of_what_is_drawn_in_them() {
    let mark = || draw::circle(Vec2::ZERO, 1.0, Color::RED);
    let emit = || {
        layer("a", || {
            mark();
            layer("b", || {
                mark();
                plot!("speed", 1.0);
            });
            mark();
        });
        layer("b", mark);
        mark();
        let _ = std::panic::catch_unwind(|| layer("a", || panic!("on purpose")));
        mark();
    };
    // A layer that is off hides the ones in it, so each round finds one level more.
    let (mut switched, mut buffer) = (Vec::new(), Buffer::new(1 << 16));
    for _ in 0..3 {
        buffer.clear();
        buffer.filter = Filter::new(&switched);
        emit_into(&mut buffer, CTX, emit);
        let layers = sites(&buffer).into_iter().filter(|(_, site)| site.kind == SiteKind::Layer);
        switched = layers.map(|(site, _)| Override { site, enabled: true }).collect();
    }
    let names: Vec<_> = named(&buffer).into_iter().map(|(_, name)| name).collect();
    assert_eq!(names, ["a/circle", "a/b/circle", "speed", "a/circle", "b/circle", "circle", "circle"]);
}

/// Otherwise a module whose iterator has a side effect would depend on the buffer's fill.
#[test]
fn a_polyline_runs_its_iterator_to_the_end_whatever_the_room() {
    let pulled = |capacity: usize| {
        let (mut buffer, mut pulled) = (Buffer::new(capacity), 0);
        emit_into(&mut buffer, CTX, || {
            draw::polyline((0..1000).map(|_| Vec2::ONE).inspect(|_| pulled += 1), Color::RED);
        });
        (pulled, buffer.dropped().draws)
    };
    assert_eq!([1 << 16, 200, 70].map(pulled), [(1000, 0), (1000, 1), (1000, 1)]);
}

struct CountsFormats<'a>(&'a Cell<u32>);
impl fmt::Display for CountsFormats<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.set(self.0.get() + 1);
        f.write_str("formatted")
    }
}

/// Runs `emit` with every call site switched against its default.
fn emitted_switched(emit: impl Fn()) -> Buffer {
    let mut probe = Buffer::new(1 << 16);
    // The thread may have described them before.
    probe.session = 1;
    emit_into(&mut probe, CTX, &emit);
    let overrides: Vec<_> = sites(&probe)
        .iter()
        .map(|&(site, description)| Override { site, enabled: !description.kind.on_by_default() })
        .collect();
    let mut buffer = Buffer::new(1 << 16);
    buffer.filter = Filter::new(&overrides);
    emit_into(&mut buffer, CTX, &emit);
    buffer
}

#[test]
fn a_disabled_site_is_described_and_evaluates_nothing() {
    let (formats, evaluations) = (Cell::new(0), Cell::new(0));
    let evaluate = || {
        evaluations.set(evaluations.get() + 1);
        CountsFormats(&formats)
    };
    let default_on = || {
        for _ in 0..3 {
            log::error!("{}", evaluate());
            plot!("x", formats.replace(formats.get() + 1));
            draw::text(
                Vec2::ZERO,
                1.0,
                Align::Center,
                Color::RED,
                format_args!("{}", CountsFormats(&formats)),
            );
            draw::polyline((0..2).map(|_| v(evaluate().0.get() as f32, 0.0)), Color::RED);
        }
    };
    let off = emitted_switched(default_on);
    // `emitted_switched` runs once with the sites on, to learn them.
    assert_eq!((formats.take(), evaluations.take()), (9, 9));
    assert_eq!((off.as_bytes(), off.dropped()), (&[][..], Dropped::default()));

    let default_off = || {
        for _ in 0..3 {
            log::debug!("{}", evaluate());
            log::trace!("{}", evaluate());
            layer("detail", || draw::point(v(evaluate().0.get() as f32, 0.0), Color::RED));
        }
    };
    let off = emitted(default_off);
    assert_eq!((formats.get(), evaluations.get()), (0, 0));
    assert_eq!((bodies(&off).len(), sites(&off).len()), (0, 3));
    assert_eq!((sites(&off)[2].1.kind, sites(&off)[2].1.name), (SiteKind::Layer, "detail"));

    let on = emitted_switched(default_off);
    assert_eq!((bodies(&on).len(), formats.get()), (9, 6));
    assert_eq!(bodies(&on)[0], Body::Log { level: Level::Debug, text: "formatted" });
}

#[test]
fn long_lines_are_cut_at_a_character_with_a_mark() {
    let long = "é".repeat(log::MAX_LINE);
    let buffer = emitted(|| {
        log::info!("{}", &long[..log::MAX_LINE - 4]);
        log::info!("a{long}{}", "tail");
    });
    let [Body::Log { text: fits, .. }, Body::Log { text: cut, .. }] = bodies(&buffer)[..] else { panic!() };
    assert_eq!(fits, &long[..log::MAX_LINE - 4]);
    assert!(cut.starts_with("aéé") && cut.ends_with("é…"), "{cut}");
    assert!((log::MAX_LINE - 1..=log::MAX_LINE).contains(&cut.len()));
}

#[test]
fn log_lines_print_with_their_source() {
    let mut out = Vec::new();
    let buffer = emitted(|| {
        log::info!("quiet");
        log::warn!("role {} unfilled", 3);
    });
    let line = line!() - 2;
    let mut table = Sites::default();
    // Without the description there is still the line.
    log::write_lines(&mut out, buffer.as_bytes(), &table, "soccer", &CTX, Level::Warn).unwrap();
    table.add(buffer.sites());
    log::write_lines(&mut out, buffer.as_bytes(), &table, "soccer", &CTX, Level::Warn).unwrap();
    let expected = format!(
        "12.500000s WARN soccer blue role 3 unfilled\n\
         12.500000s WARN soccer blue crates/record/tests/emit.rs:{line}: role 3 unfilled\n"
    );
    assert_eq!(String::from_utf8(out).unwrap(), expected);
}

#[test]
fn installs_nest_and_restore_and_nothing_installed_is_a_no_op() {
    let emit = |x: f32| draw::circle(v(x, 0.0), 1.0, Color::RED);
    let centers = |buffer: &Buffer| -> Vec<f32> {
        let x = |shape| if let Shape::Circle { center, .. } = shape { center.x } else { f32::NAN };
        shapes(buffer).into_iter().map(x).collect()
    };
    let (mut outer, mut inner) = (Buffer::new(4096), Buffer::new(4096));
    emit(0.0);
    {
        let _outer = install(&mut outer, CTX);
        emit(1.0);
        {
            let _inner = install(&mut inner, Context { mirror: true, ..CTX });
            emit(2.0);
        }
        emit(3.0);
    }
    emit(4.0);
    assert_eq!((centers(&outer), centers(&inner)), (vec![1.0, 3.0], vec![-2.0]));
}

#[test]
fn a_panicking_tick_gives_its_buffer_back() {
    let mut buffer = Buffer::new(4096);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = install(&mut buffer, CTX);
        draw::point(Vec2::ZERO, Color::RED);
        draw::polyline(
            (0..3).map(|i| if i < 2 { Vec2::ZERO } else { panic!("in the iterator") }),
            Color::RED,
        );
    }));
    assert!(result.is_err());
    draw::point(Vec2::ZERO, Color::RED);
    assert_eq!(shapes(&buffer), [Shape::Point { at: Vec2::ZERO }], "no partial item, nothing after");
}

#[test]
fn a_display_that_logs_does_not_disturb_the_line() {
    struct Nested;
    impl fmt::Display for Nested {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            log::info!("inner");
            f.write_str("outer")
        }
    }
    let buffer = emitted(|| log::info!("{Nested}"));
    let level = Level::Info;
    assert_eq!(bodies(&buffer), [Body::Log { level, text: "inner" }, Body::Log { level, text: "outer" }]);
}

#[test]
fn a_full_buffer_drops_and_counts() {
    let emit = |n: usize| {
        for i in 0..n {
            draw::circle(v(i as f32, 0.0), 1.0, Color::RED);
            plot!("i", i);
            log::warn!("{i}");
        }
    };
    let mut buffer = Buffer::new(1000);
    emit_into(&mut buffer, CTX, || emit(100));
    let kept = bodies(&buffer);
    let count = |matches: fn(&Body<'_>) -> bool| kept.iter().filter(|body| matches(body)).count() as u32;
    let dropped = buffer.dropped();
    assert!(dropped.draws > 0 && dropped.plots > 0 && dropped.logs > 0, "{dropped:?}");
    assert_eq!(dropped.draws + count(|body| matches!(body, Body::Draw { .. })), 100);
    assert_eq!(dropped.plots + count(|body| matches!(body, Body::Plot { .. })), 100);
    assert_eq!(dropped.logs + count(|body| matches!(body, Body::Log { .. })), 100);
    assert!(buffer.as_bytes().len() <= 1000);

    buffer.clear();
    assert_eq!((buffer.as_bytes().len(), buffer.dropped()), (0, Dropped::default()));

    // Too long for the 16-bit length, though the buffer has room.
    let mut large = Buffer::new(1 << 20);
    emit_into(&mut large, CTX, || {
        draw::polyline((0..8190).map(|_| Vec2::ONE), Color::RED);
        draw::polyline((0..8191).map(|_| Vec2::ONE), Color::RED);
    });
    assert_eq!((shapes(&large).len(), large.dropped().draws), (1, 1));
}

#[test]
fn buffers_append_in_order() {
    let job = |robot: usize| {
        emitted(|| {
            plot!("job"[robot], robot);
            log::info!("robot {robot}");
        })
    };
    let (mut a, mut b) = (job(0), job(1));
    let descriptions = a.sites().to_vec();
    assert_eq!((sites(&a).len(), b.sites()), (2, &[][..]));
    let mut tick = Buffer::new(4096);
    tick.append(&mut a);
    tick.append(&mut b);
    assert_eq!((tick.sites(), a.sites()), (&descriptions[..], &[][..]), "descriptions move");
    assert_eq!(tick.as_bytes(), [a.as_bytes(), b.as_bytes()].concat());

    // Room for `a` and the first item of `b`: a header, an index and a number.
    let plot = 8 + 2 + 8;
    let mut small = Buffer::new(a.as_bytes().len() + plot + 5);
    small.append(&mut a);
    small.append(&mut b);
    assert_eq!(small.as_bytes(), [a.as_bytes(), &b.as_bytes()[..plot]].concat());
    assert_eq!(small.dropped(), Dropped { logs: 1, ..Dropped::default() });
    tick.append(&mut small);
    assert_eq!(tick.dropped(), small.dropped(), "counts add up");
}

#[test]
fn descriptions_that_do_not_fit_wait_in_their_buffer() {
    let mut full = Buffer::new(4096);
    let mark = || draw::circle(Vec2::ZERO, 1.0, Color::RED);
    let mut before = usize::MAX;
    while full.sites().len() != before {
        before = full.sites().len();
        full.session += 1;
        emit_into(&mut full, CTX, mark);
    }
    let mut job = emitted(|| {
        plot!("a", 1.0);
        plot!("b", 1.0);
    });
    let waiting = job.sites().to_vec();
    full.append(&mut job);
    assert_eq!((job.sites(), full.sites().len()), (&waiting[..], before));
    full.forget_sites();
    full.append(&mut job);
    assert_eq!((full.sites(), job.sites()), (&waiting[..], &[][..]));
}

#[test]
fn interleaved_sites_are_each_described_once() {
    let buffer = emitted(|| {
        for robot in 0..10 {
            plot!("x"[robot], 0.0);
            draw_all();
            log::info!("{robot}");
        }
    });
    assert_eq!((sites(&buffer).len(), bodies(&buffer).len()), (13, 130));
    assert_eq!(buffer.dropped(), Dropped::default());
}

#[test]
fn bad_bytes_never_panic() {
    fn visit(bytes: &[u8]) -> usize {
        decode(bytes)
            .map(|item| match item.body {
                Body::Draw { shape: Shape::Polyline(points), .. } => points.iter().count(),
                _ => 1,
            })
            .sum::<usize>()
            + (0..=bytes.len()).filter(|&offset| decode_at(bytes, offset).is_some()).count()
    }
    let good = emitted(|| {
        draw_all();
        draw::polyline([Vec2::ONE; 5], Color::RED);
        plot!("p"[1], Vec3::ONE);
        plot!("q", 1.0);
        log::error!("text é");
    });
    let good = &[good.sites(), good.as_bytes()].concat()[..];
    for end in 0..good.len() {
        visit(&good[..end]);
    }
    assert_eq!(decode(&good[..good.len() - 1]).count(), decode(good).count() - 1);

    for seed in 1..=3000_u64 {
        let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as usize
        };
        let mut bytes = good.to_vec();
        for _ in 0..1 + next() % 20 {
            let at = next() % bytes.len();
            bytes[at] = next() as u8;
        }
        let noise: Vec<u8> = (0..next() % 300).map(|_| next() as u8 % 32).collect();
        let result = std::panic::catch_unwind(|| (visit(&bytes), visit(&noise)));
        assert!(result.is_ok(), "seed {seed}");
    }
}

#[test]
fn unknown_kinds_are_skipped() {
    let buffer = emitted(|| log::info!("after"));
    let mut bytes = vec![200, 0, 3, 0, 9, 9, 9, 9, 1, 2, 3];
    bytes.extend_from_slice(buffer.as_bytes());
    assert_eq!(decode(&bytes).count(), 1);
}

#[test]
fn an_item_can_be_found_again_by_its_offset() {
    let inner = emitted(|| log::info!("inner"));
    // The text of a log can hold a whole item, once its site is valid UTF-8.
    let mut like_an_item = inner.as_bytes().to_vec();
    like_an_item[4..8].copy_from_slice(b"site");
    let like_an_item = str::from_utf8(&like_an_item).unwrap();
    assert_eq!(decode(like_an_item.as_bytes()).count(), 1);

    let buffer = emitted(|| {
        draw_all();
        draw::polyline([Vec2::ONE; 5], Color::RED);
        plot!("p"[1], Vec3::ONE);
        log::warn!("{like_an_item}");
        log::error!("last");
    });
    // One that `decode` skips goes in front.
    let mut bytes = vec![200, 0, 3, 0, 9, 9, 9, 9, 1, 2, 3];
    bytes.extend_from_slice(buffer.as_bytes());

    let walk: Vec<_> = decode_with_offsets(&bytes).collect();
    assert_eq!(walk.iter().map(|(_, item)| *item).collect::<Vec<_>>(), decode(&bytes).collect::<Vec<_>>());
    assert_eq!(walk.len(), decode(buffer.as_bytes()).count());
    assert_eq!(walk[0].0, 11);
    // Every offset there is, so also the skipped item, the inside of each item and the end.
    let found = (0..bytes.len() + 20).filter_map(|offset| Some((offset, decode_at(&bytes, offset)?)));
    assert_eq!(found.collect::<Vec<_>>(), walk);
    assert_eq!(decode_at(&bytes, usize::MAX), None);
    assert_eq!(decode_at(&[], 0), None);

    let &(last, _) = walk.last().unwrap();
    assert_eq!(decode_at(&bytes[..bytes.len() - 1], last), None, "cut short");
    let inside = bytes.windows(like_an_item.len()).position(|w| w == like_an_item.as_bytes()).unwrap();
    assert!(decode(&bytes[inside..]).next().is_some(), "the trap is there");
}

#[test]
fn emitting_does_not_allocate() {
    let mut buffer = Buffer::new(1 << 16);
    let mut job = Buffer::new(1 << 16);
    let mut tick = || {
        buffer.clear();
        {
            let _guard = install(&mut buffer, CTX);
            draw_all();
            draw::polyline([Vec2::ONE; 5], Color::RED);
            plot!("p"[1], 1.0);
            log::info!("{:?} {}", Vec2::ONE, 5);
            log::debug!("off");
            job.clear();
            let _inner = install(&mut job, CTX);
            draw_all();
        }
        buffer.append(&mut job);
        // Every tick describes all its sites.
        buffer.forget_sites();
        buffer.session += 1;
        job.session += 1;
    };
    tick();
    let before = ALLOCATIONS.get();
    tick();
    assert_eq!(ALLOCATIONS.get() - before, 0);
    assert_eq!(bodies(&buffer).len(), 25);
}
