//! Unwired worker supervisor. This is not a security sandbox.
#![allow(dead_code)]
use std::{
    io::{Read, Write},
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const MAX_SOURCE: usize = 64 * 1024;
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ResultCode {
    Complete,
    Rejected,
    Failed,
    TimedOut,
    WorkerError,
}

/// Spawn one fresh worker, close its stdin, and always wait for it. The deadline covers
/// IPC and execution after spawn. The worker path must be trusted, not player-controlled.
pub(crate) fn execute(worker: &Path, source: &[u8], timeout: Duration) -> ResultCode {
    if source.len() > MAX_SOURCE {
        return ResultCode::Rejected;
    }
    let start = Instant::now();
    let mut command = Command::new(worker);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // Linux only: apply before exec so startup and compilation are also covered.
    // SAFETY: the child-side closure only calls async-signal-safe setrlimit and
    // constructs an OS error on failure; it does not touch shared Rust state.
    #[cfg(target_os = "linux")]
    unsafe {
        use std::os::unix::process::CommandExt;
        command.pre_exec(|| {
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
    let mut stdin = child.stdin.take().expect("piped stdin");
    let mut stdout = child.stdout.take().expect("piped stdout");
    let input = source.to_vec();
    // Dedicated bounded buffers prevent a worker that stops reading/writing from blocking
    // the supervising thread. Killing the worker closes the other ends of these pipes.
    let writer = thread::spawn(move || stdin.write_all(&input));
    let reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout
            .by_ref()
            .take(2)
            .read_to_end(&mut bytes)
            .map(|_| bytes)
    });
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => {}
        }
        if start.elapsed() >= timeout {
            timed_out = true;
            let _ = child.kill();
            break child.wait().ok();
        }
        thread::sleep(Duration::from_millis(2).min(timeout.saturating_sub(start.elapsed())));
    };
    let written = writer.join();
    let response = reader.join();
    if timed_out {
        return ResultCode::TimedOut;
    }
    if !status.is_some_and(|s| s.success()) || !matches!(written, Ok(Ok(()))) {
        return ResultCode::WorkerError;
    }
    match response {
        Ok(Ok(bytes)) if bytes == b"C" => ResultCode::Complete,
        Ok(Ok(bytes)) if bytes == b"R" => ResultCode::Rejected,
        Ok(Ok(bytes)) if bytes == b"F" => ResultCode::Failed,
        _ => ResultCode::WorkerError,
    }
}
