//! How a call waits for a group another thread is in. The waiting threads look again only after a
//! minute unless they are woken, so a wake that gets lost fails the test instead of costing 1 ms.
use super::*;
use std::sync::mpsc::{Receiver, channel};

const SOON: Duration = Duration::from_secs(10);

/// Export 0 answers what the game's `next_long` does, 1 echoes its argument, 2 traps after
/// `next_long`.
pub(super) fn target() -> WasmMod {
    let id = crate::boundary::import_id("StructureRandom", "next_long").unwrap();
    let ask = format!(
        "i32.const {id} i32.const 0 i32.const 0 i32.const 2048 i32.const 8 call $host drop"
    );
    module(&format!(
        "local.get 0 i32.eqz if (result i64) {ask} i64.const 8796093022216 else \
         local.get 0 i32.const 2 i32.eq if (result i64) {ask} unreachable else \
         i64.const 2199023255556 end end"
    ))
}

/// Calls `export` of `module`, which runs `inside` while it holds the group.
pub(super) fn hold(module: &WasmMod, export: u32, inside: impl FnMut() -> i64) -> Option<i64> {
    let mut random = Random(inside);
    let mut frame = Frame::default();
    frame.set_structure_random_mut(&mut random);
    module.call(CallClass::Load, frame, export, None, |_| {}, |r| r.take())
}

fn echo(module: &WasmMod, class: CallClass) -> Option<u32> {
    module.call(
        class,
        Frame::default(),
        1,
        None,
        |w| w.put(&42u32),
        |r| r.take(),
    )
}

/// Runs `f` on a guest thread whose waiting calls are only woken.
fn woken<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> Receiver<R> {
    let (send, receive) = channel();
    std::thread::spawn(move || {
        crate::test_stack::on_guest_stack(move || {
            TEST_RECHECK.set(Duration::from_secs(60));
            let _ = send.send(f());
        })
    });
    receive
}

/// Waits until `count` calls wait for `module`'s group.
fn until_waiting(module: &WasmMod, count: usize) {
    let start = Instant::now();
    loop {
        let holder = module.running.holder.lock().unwrap();
        if module.running.waiting.load(Ordering::Relaxed) == count {
            return;
        }
        drop(holder);
        assert!(start.elapsed() < SOON, "no {count} calls wait");
        std::thread::yield_now();
    }
}

#[test]
fn a_waiting_call_wakes_when_the_holder_returns_traps_or_panics() {
    crate::test_stack::on_guest_stack(|| {
        for class in [CallClass::Hook, CallClass::Worker] {
            for (export, panics, answer) in
                [(0, false, Some(42)), (2, false, None), (0, true, None)]
            {
                let module = target();
                let other = module.clone();
                let mut waiter = None;
                let held = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    hold(&module, export, || {
                        let other = other.clone();
                        waiter = Some(woken(move || echo(&other, class)));
                        until_waiting(&module, 1);
                        assert!(!panics, "the holder panics");
                        7
                    })
                }));
                assert_eq!(held.is_err(), panics);
                assert_eq!(waiter.unwrap().recv_timeout(SOON), Ok(answer));
                assert_eq!(module.is_stopped(), answer.is_none());
            }
        }
    })
}

#[test]
fn many_waiting_calls_all_get_their_turn() {
    const THREADS: usize = 12;
    const CALLS: usize = 300;
    crate::test_stack::on_guest_stack(|| {
        let module = target();
        let mut waiters = Vec::new();
        hold(&module, 0, || {
            for index in 0..THREADS {
                let other = module.clone();
                let class = [CallClass::Hook, CallClass::Worker, CallClass::Callback][index % 3];
                waiters.push(woken(move || {
                    (0..CALLS)
                        .filter(|_| echo(&other, class) == Some(42))
                        .count()
                }));
            }
            until_waiting(&module, THREADS);
            7
        });
        for waiter in waiters {
            assert_eq!(waiter.recv_timeout(SOON * 3), Ok(CALLS));
        }
        assert_eq!(module.running.waiting.load(Ordering::Relaxed), 0);
        assert!(!module.is_stopped());
    })
}

/// While others wait, a call that may not wait answers as if none did.
#[test]
fn payload_release_and_nested_calls_never_join_the_waiting_ones() {
    crate::test_stack::on_guest_stack(|| {
        let module = target();
        let other = module.clone();
        let mut waiter = None;
        hold(&module, 0, || {
            let waiting = other.clone();
            waiter = Some(woken(move || echo(&waiting, CallClass::Hook)));
            until_waiting(&module, 1);
            let other = other.clone();
            let refusals = woken(move || {
                let ask = |mode, id| {
                    other.try_call(
                        mode,
                        Frame::default(),
                        id,
                        None,
                        |_| panic!("encoded for a held group"),
                        |r| r.take::<u32>(),
                    )
                };
                assert!(matches!(
                    ask(CallMode::Payload, 1),
                    Err(Busy::Payload(holder)) if &*holder.owner == "test"
                ));
                let hook = CallMode::Ordinary(CallClass::Hook);
                assert!(matches!(
                    ask(hook, crate::prepared::RELEASE),
                    Err(Busy::Refused)
                ));
                let nesting = target();
                hold(&nesting, 0, || {
                    for class in [CallClass::Hook, CallClass::Worker, CallClass::Load] {
                        let nested = ask(CallMode::Ordinary(class), 1);
                        assert!(matches!(nested, Err(Busy::Refused)), "{class:?}");
                        assert!(take_refusal().contains("held by mod test export 0"));
                    }
                    assert!(matches!(ask(CallMode::Payload, 1), Err(Busy::Refused)));
                    7
                })
            });
            // Answered while the group is still held.
            assert_eq!(refusals.recv_timeout(SOON), Ok(Some(7)));
            until_waiting(&module, 1);
            7
        });
        assert_eq!(waiter.unwrap().recv_timeout(SOON), Ok(Some(42)));
        assert!(!module.is_stopped());
    })
}

#[test]
#[ignore = "daily"]
fn a_hook_is_refused_after_five_seconds_and_a_worker_waits_on() {
    crate::test_stack::on_guest_stack(|| {
        let module = target();
        let start = |class| {
            let (other, (send, receive)) = (module.clone(), channel());
            std::thread::spawn(move || {
                crate::test_stack::on_guest_stack(move || {
                    let start = Instant::now();
                    let answer = echo(&other, class);
                    let _ = send.send((answer, start.elapsed(), take_refusal()));
                })
            });
            receive
        };
        let mut worker = None;
        // In a native import, so no guest deadline ends the hold.
        hold(&module, 0, || {
            worker = Some(start(CallClass::Worker));
            let hook = start(CallClass::Hook);
            let (answer, waited, why) = hook.recv_timeout(SOON).unwrap();
            assert_eq!(answer, None);
            assert!(waited >= Duration::from_secs(5), "{waited:?}");
            assert!(why.contains("held by mod test export 0"), "{why}");
            7
        });
        let (answer, waited, _) = worker.unwrap().recv_timeout(SOON).unwrap();
        assert_eq!(answer, Some(42));
        assert!(waited >= Duration::from_secs(5), "{waited:?}");
        assert!(!module.is_stopped());
    })
}
