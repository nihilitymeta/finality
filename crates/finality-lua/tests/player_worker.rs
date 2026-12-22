#[path = "../src/player_worker.rs"]
mod player_worker;
use player_worker::{ResultCode, execute};
use std::{path::Path, time::Duration};
fn worker() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_player-worker"))
}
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
    use std::{fs, os::unix::fs::PermissionsExt};
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("worker");
    let pidfile = dir.path().join("pid");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\necho $$ > '{}'\nexec sleep 30\n",
            pidfile.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(
        execute(&script, &vec![b'a'; 65536], Duration::from_millis(300)),
        ResultCode::TimedOut
    );
    let pid: u32 = fs::read_to_string(pidfile).unwrap().trim().parse().unwrap();
    // On Linux /proc disappears only after the child has been reaped.
    #[cfg(target_os = "linux")]
    assert!(!Path::new(&format!("/proc/{pid}")).exists());
    #[cfg(not(target_os = "linux"))]
    let _ = pid;
}
