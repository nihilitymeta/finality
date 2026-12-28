//! What a client's frame waits for a mod the server's tick is in. Run in release:
//! ```sh
//! cargo test --release -p horizon-mod-wasm --lib store_wait_bench -- --ignored --nocapture
//! ```
//! A tick is 200 calls that hold the group for 50 us each, with 2 us between them, every 50 ms; a
//! frame is 40 calls of 5 us, 60 times a second. A frame's wait is its time beyond its own calls'.
use super::store_wait::{hold, target};
use super::*;

const TICKS: u32 = 400;

fn spin(time: Duration) {
    let start = Instant::now();
    while start.elapsed() < time {
        std::hint::spin_loop();
    }
}

fn row(name: &str, mut times: Vec<Duration>) {
    times.sort_unstable();
    let at = |part: usize| times[(times.len() - 1) * part / 100].as_secs_f64() * 1e3;
    println!(
        "{name:<34} n={:<6} P50 {:>7.3} ms  P90 {:>7.3} ms  P99 {:>7.3} ms  worst {:>7.3} ms",
        times.len(),
        at(50),
        at(90),
        at(99),
        at(100)
    );
}

/// `count` calls holding for `inside`, `between` apart: the time each took beyond `inside`.
fn calls(module: &WasmMod, count: u32, inside: Duration, between: Duration) -> Vec<Duration> {
    (0..count)
        .map(|_| {
            let start = Instant::now();
            let mut held = Duration::ZERO;
            let answer = hold(module, 0, || {
                let start = Instant::now();
                spin(inside);
                held = start.elapsed();
                7
            });
            assert_eq!(answer, Some(7));
            let waited = start.elapsed().saturating_sub(held);
            spin(between);
            waited
        })
        .collect()
}

#[test]
#[ignore = "measurement"]
fn frames_beside_a_ticking_server() {
    crate::test_stack::on_guest_stack(|| {
        let module = target();
        let us = Duration::from_micros;
        let start = Instant::now();
        const N: u32 = 200_000;
        for _ in 0..N {
            call_at(&module, 1);
        }
        println!("an uncontended call: {:?}", start.elapsed() / N);
        let (ticking, done) = (AtomicBool::new(false), AtomicBool::new(false));
        std::thread::scope(|scope| {
            let server = horizon_guest_stack::builder()
                .spawn_scoped(scope, || {
                    let mut ticks = Vec::new();
                    let mut next = Instant::now();
                    for _ in 0..TICKS {
                        next += Duration::from_millis(50);
                        let start = Instant::now();
                        ticking.store(true, Ordering::Relaxed);
                        calls(&module, 200, us(50), us(2));
                        ticking.store(false, Ordering::Relaxed);
                        ticks.push(start.elapsed());
                        std::thread::sleep(next.saturating_duration_since(Instant::now()));
                    }
                    done.store(true, Ordering::Relaxed);
                    ticks
                })
                .unwrap();
            let (mut beside, mut alone, mut each) = (Vec::new(), Vec::new(), Vec::new());
            let mut next = Instant::now();
            while !done.load(Ordering::Relaxed) {
                next = (next + us(16_667)).max(Instant::now());
                let before = ticking.load(Ordering::Relaxed);
                let waits = calls(&module, 40, us(5), us(5));
                let frame = waits.iter().sum();
                if before || ticking.load(Ordering::Relaxed) {
                    beside.push(frame);
                    each.extend(waits);
                } else {
                    alone.push(frame);
                }
                std::thread::sleep(next.saturating_duration_since(Instant::now()));
            }
            row("frame's wait, beside a tick", beside.clone());
            row("frame's wait, no tick", alone.clone());
            row("frame's wait, all", [beside, alone].concat());
            row("one call's wait, beside a tick", each);
            row("tick (10.4 ms of its own)", server.join().unwrap());
        });
    })
}
