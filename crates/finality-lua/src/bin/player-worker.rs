//! Experimental standalone worker; not an OS sandbox.
#[path = "../player_vm.rs"]
mod player_vm;
use std::{
    io::{Read, Write},
    sync::{Arc, atomic::AtomicBool},
};

const MAX_SOURCE: usize = 64 * 1024;
fn main() {
    // One request per process; EOF terminates the request. Never emit diagnostics to stdout.
    let mut source = Vec::new();
    if std::io::stdin()
        .lock()
        .take((MAX_SOURCE + 1) as u64)
        .read_to_end(&mut source)
        .is_err()
    {
        std::process::exit(1);
    }
    let outcome = player_vm::run(
        &source,
        player_vm::Limits {
            source_bytes: MAX_SOURCE,
            heap_bytes: 8 * 1024 * 1024,
            interrupts: 100_000,
        },
        Arc::new(AtomicBool::new(false)),
    );
    let code = match outcome {
        player_vm::Outcome::Complete => b'C',
        player_vm::Outcome::Rejected => b'R',
        player_vm::Outcome::Cancelled => b'X',
        player_vm::Outcome::Failed => b'F',
    };
    if std::io::stdout().write_all(&[code]).is_err() {
        std::process::exit(1);
    }
}
