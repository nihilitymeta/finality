#[path = "../src/player_worker.rs"]
mod player_worker;
use player_worker::{ResultCode, execute};
use std::{path::Path, time::Duration};
fn worker() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_player-worker"))
}
#[cfg(unix)]
#[test]
fn requests_and_fresh_processes() {
    let t = Duration::from_secs(10);
    assert_eq!(execute(worker(), b"secret = 42", t), ResultCode::Complete);
    assert_eq!(
        execute(
            worker(),
            b"if secret ~= nil or horizon ~= nil or os ~= nil then missing() end",
            t
        ),
        ResultCode::Complete
    );
    assert_eq!(execute(worker(), b"local =", t), ResultCode::Failed);
    assert_eq!(
        execute(worker(), &vec![b'a'; 65537], t),
        ResultCode::Rejected
    );
    assert_eq!(
        execute(worker(), b"while true do end", t),
        ResultCode::Failed
    );
    assert_eq!(
        execute(
            worker(),
            b"local t = {}; while true do t[#t+1] = 'abcdefgh' end",
            t
        ),
        ResultCode::Failed
    );
}
#[cfg(unix)]
#[test]
fn timeout_kills_and_reaps_then_restart() {
    // Zero deadline exercises termination regardless of the VM's cooperative limits.
    for _ in 0..3 {
        assert_eq!(
            execute(worker(), b"while true do end", Duration::ZERO),
            ResultCode::TimedOut
        );
    }
    assert_eq!(
        execute(worker(), b"local x = 1", Duration::from_secs(10)),
        ResultCode::Complete
    );
}
#[test]
fn missing_worker_is_error() {
    assert_eq!(
        execute(
            Path::new("/nonexistent/finality-worker"),
            b"",
            Duration::from_secs(1)
        ),
        ResultCode::WorkerError
    );
}

#[cfg(unix)]
#[test]
fn stalled_worker_is_killed_and_reaped() {
    use std::fs;
    // A checked-in fixture avoids ETXTBSY when a concurrent fork inherits a
    // just-created script's writable file descriptor before that child execs.
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/stalled-worker.sh");
    let pidfile = std::env::temp_dir().join(format!(
        "finality-stalled-worker-{}.pid",
        std::process::id()
    ));
    let _ = fs::remove_file(&pidfile);
    assert_eq!(
        execute(&script, &vec![b'a'; 65536], Duration::from_millis(300)),
        ResultCode::TimedOut
    );
    let pid: u32 = fs::read_to_string(&pidfile)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    fs::remove_file(pidfile).unwrap();
    // On Linux /proc disappears only after the child has been reaped.
    #[cfg(target_os = "linux")]
    assert!(!Path::new(&format!("/proc/{pid}")).exists());
    #[cfg(not(target_os = "linux"))]
    let _ = pid;
}

#[cfg(unix)]
#[test]
fn inherited_pipes_do_not_block_supervisor() {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/inherited-pipes.sh");
    let start = std::time::Instant::now();
    assert_eq!(
        execute(&script, b"", Duration::from_secs(1)),
        ResultCode::Complete
    );
    assert!(start.elapsed() < Duration::from_secs(2));
}

#[cfg(unix)]
#[test]
fn observed_exit_is_rejected_if_supervisor_delayed_past_deadline() {
    let mut observed_exit = false;
    let result = player_worker::execute_with_hook(
        worker(),
        b"local x = 1",
        Duration::from_millis(300),
        |exited| {
            if exited {
                observed_exit = true;
                std::thread::sleep(Duration::from_millis(350));
            }
        },
    );
    assert!(observed_exit, "test must exercise an already-reaped child");
    assert_eq!(result, ResultCode::TimedOut);
}
