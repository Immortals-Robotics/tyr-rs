//! What the plumbing between threads costs, and how late ticks start.

#![allow(clippy::print_stdout)]

use std::hint::black_box;
use std::sync::Arc;
use std::thread;
use std::time::Instant;

use base::time::Duration;
use tyr::clock::Clock;
use tyr::os::{Priority, set_priority};
use tyr::sync::{Slot, queue};
use tyr::ticker::{Ticker, wait};

const HANG: Duration = Duration::from_secs(10);

fn main() {
    let slot = Slot::new([0_u8; 4096]);
    let (mut seen, mut out) = (0, [0_u8; 4096]);
    testkit::bench("slot: publish 4 kB", || slot.publish(black_box(&[1; 4096])));
    testkit::bench("slot: read 4 kB", || {
        seen = 0;
        slot.read(&mut seen, black_box(&mut out))
    });
    testkit::bench("slot: nothing new", || slot.read(&mut seen, black_box(&mut out)));

    let (sender, receiver) = queue(8);
    testkit::bench("queue: push and pop", || {
        sender.push(black_box(1_u64));
        receiver.pop(Duration::ZERO)
    });

    let slot = Arc::new(Slot::new(Instant::now()));
    let reader = slot.clone();
    wake_up(
        "slot: wake a thread",
        |now| slot.publish(&now),
        move || {
            let (mut seen, mut sent) = (0, Instant::now());
            move || reader.wait(&mut seen, &mut sent, HANG).then_some(sent)
        },
    );
    let (sender, receiver) = queue(8);
    wake_up("queue: wake a thread", |now| _ = sender.push(now), move || move || receiver.pop(HANG).ok());

    lateness("tick at 100 Hz");
    match set_priority(Priority::Realtime) {
        Ok(()) => lateness("tick at 100 Hz, real-time"),
        Err(error) => println!("no real-time priority: {error}"),
    }
}

/// How late ticks start, over 3 seconds.
fn lateness(name: &str) {
    let clock = Clock::start();
    let mut ticker = Ticker::new(Duration::from_millis(10), clock.now());
    let mut late = [(); 300].map(|()| wait(&mut ticker, &clock).1);
    late.sort_unstable();
    println!("{name:32} median {}  max {}  overruns {}", late[150], late[299], ticker.overruns());
}

/// Time from just before a send to the return of the receive on a sleeping thread.
fn wake_up<R: FnMut() -> Option<Instant>>(
    name: &str,
    send: impl Fn(Instant),
    receiver: impl FnOnce() -> R + Send + 'static,
) {
    const ROUNDS: usize = 2000;
    let thread = thread::spawn(move || {
        let mut receive = receiver();
        let mut times: Vec<_> = (0..ROUNDS)
            .map(|_| receive().map(|sent| sent.elapsed()).expect("a message arrives in time"))
            .collect();
        times.sort_unstable();
        times
    });
    // Not a fixed number: a slot skips what the receiver was too late for.
    while !thread.is_finished() {
        // Long enough for the receiver to fall asleep again.
        thread::sleep(std::time::Duration::from_micros(300));
        send(Instant::now());
    }
    let times = thread.join().expect("the receiver does not panic");
    println!("{name:32} median {:?}  99% {:?}", times[ROUNDS / 2], times[ROUNDS * 99 / 100]);
}
