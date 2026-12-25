//! Prints what one debug call costs: `cargo run --release -p record --example emit_cost`.

#![allow(clippy::print_stdout)]

use std::hint::black_box;
use std::time::Instant;

use base::{Timestamp, Vec2};
use record::buffer::{Buffer, Filter, Override};
use record::item::{Body, decode};
use record::sink::{Context, install};
use record::{Color, draw, log, plot};

const CALLS: usize = 1000;
const TICKS: usize = 2000;
const CTX: Context = Context { module: 0, team: None, tick: 0, time: Timestamp::ZERO, mirror: false };

/// One tick, in ns per call.
fn time(call: &mut impl FnMut(usize)) -> f64 {
    let start = Instant::now();
    (0..CALLS).for_each(call);
    start.elapsed().as_nanos() as f64 / CALLS as f64
}

/// The fastest tick; the minimum leaves out interruptions by other work.
fn cost(buffer: &mut Buffer, mut call: impl FnMut(usize)) -> f64 {
    (0..TICKS).fold(f64::MAX, |best, _| {
        buffer.clear();
        let _guard = install(buffer, CTX);
        best.min(time(&mut call))
    })
}

fn main() {
    let mut buffer = Buffer::new(1 << 20);
    let circle = |i: usize| draw::circle(Vec2::new(black_box(i as f32), 0.0), 40.0, Color::RED);

    println!("enabled circle   {:5.2} ns", cost(&mut buffer, circle));
    println!("enabled plot     {:5.2} ns", cost(&mut buffer, |i| plot!("i"[3], black_box(i as f32))));
    println!("enabled log      {:5.2} ns", cost(&mut buffer, |i| log::info!("robot {} lost", black_box(i))));
    println!("disabled log     {:5.2} ns", cost(&mut buffer, |i| log::debug!("robot {} lost", black_box(i))));

    cost(&mut buffer, circle);
    let off: Vec<_> = decode(buffer.as_bytes())
        .filter(|item| matches!(item.body, Body::Site(_)))
        .map(|item| Override { site: item.site, enabled: false })
        .collect();
    buffer.filter = Filter::new(&off);
    println!("disabled circle  {:5.2} ns", cost(&mut buffer, circle));

    let nothing = (0..TICKS).fold(f64::MAX, |best, _| best.min(time(&mut { circle })));
    println!("not installed    {nothing:5.2} ns");
    println!("the loop alone   {:5.2} ns", cost(&mut buffer, |i| _ = black_box(i as f32)));

    let start = Instant::now();
    for _ in 0..TICKS {
        buffer.clear();
        let _guard = install(&mut buffer, CTX);
    }
    println!("clear and install {:4.1} ns", start.elapsed().as_nanos() as f64 / TICKS as f64);
    println!("item sizes: circle 32 B, plot 18 B, log 8 B + text, site 16 B + name + path");
}
