//! Unwired worker supervisor. This is not a security sandbox.
#![allow(dead_code)]
use std::{path::Path, time::Duration};

const MAX_SOURCE: usize = 64 * 1024;
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ResultCode {
    Complete,
    Rejected,
    Failed,
    TimedOut,
    WorkerError,
    Unavailable,
}

/// The worker path must be trusted, not player-controlled.
#[cfg(unix)]
pub(crate) fn execute(worker: &Path, source: &[u8], timeout: Duration) -> ResultCode {
    // No runtime flag, configuration, or host probe can authorize this incomplete boundary.
    let _ = (worker, source, timeout);
    ResultCode::Unavailable
}

#[cfg(all(unix, test))]
pub(crate) fn execute_with_hook(
    worker: &Path,
    source: &[u8],
    timeout: Duration,
    hook: impl FnMut(bool),
) -> ResultCode {
    execute_inner(worker, source, timeout, hook)
}

#[cfg(all(unix, test))]
pub(crate) fn execute_fixture(worker: &Path, source: &[u8], timeout: Duration) -> ResultCode {
    execute_inner(worker, source, timeout, |_| {})
}

#[cfg(all(unix, test))]
fn execute_inner(
    worker: &Path,
    source: &[u8],
    timeout: Duration,
    mut after_wait: impl FnMut(bool),
) -> ResultCode {
    use std::{
        io::{ErrorKind, Read, Write},
        os::fd::AsRawFd,
        process::{Command, Stdio},
        thread,
        time::Instant,
    };
    if source.len() > MAX_SOURCE {
        return ResultCode::Rejected;
    }
    let start = Instant::now();
    let mut command = Command::new(worker);
    command
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // SAFETY: child-side operations are async-signal-safe syscalls and touch no shared Rust state.
    #[cfg(target_os = "linux")]
    unsafe {
        use std::os::unix::process::CommandExt;
        command.pre_exec(|| {
            // Fail closed if the kernel cannot enforce either prerequisite. CLOEXEC
            // preserves stdio while preventing accidental inheritance at exec.
            if libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, 4u32) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            let limit = libc::rlimit {
                rlim_cur: 256 * 1024 * 1024,
                rlim_max: 256 * 1024 * 1024,
            };
            if libc::setrlimit(libc::RLIMIT_AS, &limit) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let Ok(mut child) = command.spawn() else {
        return ResultCode::WorkerError;
    };
    let mut stdin = child.stdin.take();
    let mut stdout = child.stdout.take().expect("piped stdout");
    // SAFETY: fcntl operates on live, owned descriptors, and does not retain pointers.
    let nonblocking = |fd| unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        flags >= 0 && libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) >= 0
    };
    if !nonblocking(stdin.as_ref().expect("piped stdin").as_raw_fd())
        || !nonblocking(stdout.as_raw_fd())
    {
        let _ = child.kill();
        let _ = child.wait();
        return ResultCode::WorkerError;
    }
    let mut sent = 0;
    let mut output = [0u8; 2];
    let mut received = 0;
    let mut io_error = false;
    loop {
        if let Some(pipe) = stdin.as_mut() {
            if sent == source.len() {
                stdin = None;
            } else {
                match pipe.write(&source[sent..]) {
                    Ok(0) => io_error = true,
                    Ok(n) => sent += n,
                    Err(e)
                        if e.kind() == ErrorKind::WouldBlock
                            || e.kind() == ErrorKind::Interrupted => {}
                    Err(_) => io_error = true,
                }
                if sent == source.len() {
                    stdin = None;
                }
            }
        }
        if received < output.len() {
            match stdout.read(&mut output[received..]) {
                Ok(n) => received += n,
                Err(e)
                    if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::Interrupted => {}
                Err(_) => io_error = true,
            }
        }
        let status = match child.try_wait() {
            Ok(status) => status,
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return ResultCode::WorkerError;
            }
        };
        after_wait(status.is_some());
        if status.is_some() {
            // Recheck buffered output once after exit, without waiting for pipe EOF: a
            // descendant may have inherited the pipe. Two bytes are enough to reject it.
            if received < output.len() {
                match stdout.read(&mut output[received..]) {
                    Ok(n) => received += n,
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                    Err(_) => io_error = true,
                }
            }
        }
        let outcome = status.map(|status| {
            if !status.success() || io_error || sent != source.len() || received != 1 {
                return ResultCode::WorkerError;
            }
            match output[0] {
                b'C' => ResultCode::Complete,
                b'R' => ResultCode::Rejected,
                b'F' => ResultCode::Failed,
                _ => ResultCode::WorkerError,
            }
        });
        // Acceptance requires observing and validating completion strictly before the
        // deadline; the clock sample, not child exit time, is the acceptance point.
        if start.elapsed() >= timeout {
            if status.is_none() {
                let _ = child.kill();
                let _ = child.wait();
            }
            return ResultCode::TimedOut;
        }
        if let Some(outcome) = outcome {
            return outcome;
        }
        if io_error || received == 2 {
            let _ = child.kill();
            let _ = child.wait();
            return ResultCode::WorkerError;
        }
        thread::sleep(Duration::from_millis(2).min(timeout.saturating_sub(start.elapsed())));
    }
}

/// The nonblocking pipe supervisor has not been implemented on non-Unix platforms.
#[cfg(not(unix))]
pub(crate) fn execute(_worker: &Path, source: &[u8], _timeout: Duration) -> ResultCode {
    let _ = source;
    ResultCode::Unavailable
}
