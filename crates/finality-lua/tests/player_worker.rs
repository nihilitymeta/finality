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

#[cfg(target_os = "linux")]
#[test]
fn linux_exec_clears_environment_and_inheritable_descriptors_and_sets_no_new_privs() {
    use std::os::fd::AsRawFd;
    let file = std::fs::File::open("/dev/null").unwrap();
    // Test-only: use a high descriptor, with CLOEXEC deliberately cleared.
    let fd = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_DUPFD, 200) };
    assert_eq!(fd, 200, "test requires descriptor 200 to be free");
    let script =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/worker-prerequisites.sh");
    let result = execute(&script, b"", Duration::from_secs(5));
    unsafe { libc::close(fd) };
    assert_eq!(result, ResultCode::Complete);
}

#[cfg(target_os = "linux")]
#[test]
fn linux_launch_fails_closed_when_required_syscalls_are_denied() {
    const CHILD: &str = "FINALITY_SECCOMP_TEST_CHILD";
    if let Ok(which) = std::env::var(CHILD) {
        let denied = match which.as_str() {
            "close_range" => libc::SYS_close_range,
            "prctl" => libc::SYS_prctl,
            _ => panic!("unexpected test mode"),
        } as u32;
        // Apply the irreversible test filter only in a dedicated subprocess.
        let filter = [
            libc::sock_filter {
                code: 0x20,
                jt: 0,
                jf: 0,
                k: 0,
            }, // seccomp_data.nr
            libc::sock_filter {
                code: 0x15,
                jt: 0,
                jf: 1,
                k: denied,
            },
            libc::sock_filter {
                code: 0x06,
                jt: 0,
                jf: 0,
                k: 0x0005_0000 | libc::EPERM as u32,
            },
            libc::sock_filter {
                code: 0x06,
                jt: 0,
                jf: 0,
                k: 0x7fff_0000,
            },
        ];
        let program = libc::sock_fprog {
            len: filter.len() as u16,
            filter: filter.as_ptr() as *mut _,
        };
        unsafe {
            assert_eq!(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0), 0);
            assert_eq!(
                libc::prctl(libc::PR_SET_SECCOMP, libc::SECCOMP_MODE_FILTER, &program),
                0
            );
        }
        assert_eq!(
            execute(worker(), b"", Duration::from_secs(5)),
            ResultCode::WorkerError
        );
        return;
    }
    for denied in ["close_range", "prctl"] {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "linux_launch_fails_closed_when_required_syscalls_are_denied",
            ])
            .env(CHILD, denied)
            .status()
            .unwrap();
        assert!(status.success(), "subprocess failed for {denied}");
    }
}
