//! One process: a wasm instance that can be paused, copied and resumed.
//!
//! Two mechanisms work together. Wasmtime pauses a computing process after each time slice.
//! Binaryen's asyncify lets the host unwind a process's call stack into its own memory when it
//! waits or calls `fork`, `setjmp` or `longjmp`, and rewind it later: `fork` copies the memory
//! into a second instance and rewinds both.
use crate::kernel::*;
use crate::programs;
use std::collections::HashMap;
use std::future::Future;
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll, Waker};
use wasmtime::*;

/// Instructions before the next process has its turn: about a third of a millisecond.
const SLICE: u64 = 1_000_000;
/// Room for an unwound call stack, in each process's own memory.
const STACK_BYTES: i32 = 128 * 1024;
/// Saved call stacks, for `longjmp`.
/// Where the C stack ends: `stack-size` in build-programs.sh.
const C_STACK_BYTES: i32 = 128 * 1024;
const JUMP_BYTES: usize = 2 << 20;
/// Work for a process on the host, in units of roughly a microsecond, before others have a turn.
const HOST_WORK: u32 = 1000;
/// What a call that copies files counts as.
const FILE_WORK: u32 = 50;
const PROCESS_MEMORY: usize = 8 << 20;
const COMPUTER_MEMORY: usize = 32 << 20;
/// All computers of the server together.
const SERVER_MEMORY: usize = 1 << 30;
static SERVER_USED: AtomicUsize = AtomicUsize::new(0);

/// Why a process returned to the host.
#[derive(Clone, Copy)]
pub enum Action {
    Setjmp(i32),
    Longjmp(i32, i32),
    Fork,
    Read(i32, i32, i32),
    Write(i32, i32, i32),
    Wait(i32, i32),
    Suspend,
    /// Until this time.
    Sleep(i64),
    /// Until this descriptor can be read, or this time.
    Ready(i32, Option<i64>),
}
/// Ends a process from inside an import.
#[derive(Debug)]
pub enum Leave {
    /// As `waitpid` reports it.
    Exit(i32),
    Exec(Exec),
}
#[derive(Debug, Clone)]
pub struct Exec {
    pub args: Vec<Vec<u8>>,
    pub env: Vec<Vec<u8>>,
}
impl std::fmt::Display for Leave {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for Leave {}

pub struct State {
    kernel: Arc<Locked<Kernel>>,
    pid: i32,
    exec: Exec,
    action: Option<Action>,
    /// The result a suspended import returns once its stack is rewound.
    resume: Option<i32>,
    /// Address of the asyncify buffer.
    stack: i32,
    memory: usize,
    last_growth: usize,
    /// Host work since others last had a turn.
    work: u32,
    computer_used: Arc<AtomicUsize>,
}
impl ResourceLimiter for State {
    fn memory_growing(&mut self, now: usize, want: usize, _: Option<usize>) -> Result<bool> {
        let more = want.saturating_sub(now);
        let used = self.computer_used.load(Ordering::Relaxed) + more;
        if want > PROCESS_MEMORY || used > COMPUTER_MEMORY {
            return Ok(false);
        }
        if SERVER_USED.fetch_add(more, Ordering::Relaxed) + more > SERVER_MEMORY {
            SERVER_USED.fetch_sub(more, Ordering::Relaxed);
            return Ok(false);
        }
        self.computer_used.store(used, Ordering::Relaxed);
        self.memory += more;
        self.last_growth = more;
        Ok(true)
    }
    /// Allowed, but the system had none left.
    fn memory_grow_failed(&mut self, _: Error) -> Result<()> {
        let more = std::mem::take(&mut self.last_growth);
        self.memory -= more;
        self.computer_used.fetch_sub(more, Ordering::Relaxed);
        SERVER_USED.fetch_sub(more, Ordering::Relaxed);
        Ok(())
    }
    fn table_growing(&mut self, _: usize, want: usize, _: Option<usize>) -> Result<bool> {
        Ok(want <= 100_000)
    }
}
impl Drop for State {
    fn drop(&mut self) {
        self.computer_used.fetch_sub(self.memory, Ordering::Relaxed);
        SERVER_USED.fetch_sub(self.memory, Ordering::Relaxed);
    }
}
type Ctx<'a> = Caller<'a, State>;

fn memory(c: &mut Ctx) -> Result<Memory> {
    let memory = c.get_export("memory").and_then(Extern::into_memory);
    memory.ok_or_else(|| format_err!("no memory"))
}
fn put(c: &mut Ctx, at: i32, data: &[u8]) -> Result<()> {
    Ok(memory(c)?.write(c, at as u32 as usize, data)?)
}
fn int(c: &mut Ctx, at: i32) -> Result<i32> {
    let mut b = [0; 4];
    memory(c)?.read(c, at as u32 as usize, &mut b)?;
    Ok(i32::from_le_bytes(b))
}
fn cstr(c: &mut Ctx, at: i32) -> Result<Vec<u8>> {
    let m = memory(c)?;
    let rest = m.data(&*c).get(at as u32 as usize..).unwrap_or(&[]);
    let end = rest.iter().take(64 * 1024).position(|&b| b == 0);
    Ok(rest[..end.ok_or_else(|| format_err!("bad string"))?].to_vec())
}
/// An empty path for one that no file can have.
fn path(c: &mut Ctx, at: i32) -> Result<String> {
    let bytes = cstr(c, at)?;
    let long = bytes.len() > finality_vfs::MAX_PATH;
    Ok(String::from_utf8(bytes)
        .ok()
        .filter(|_| !long)
        .unwrap_or_default())
}
/// Hand a program some text, cut to its room.
fn say(c: &mut Ctx, out: i32, max: i32, text: &str) -> Result<()> {
    let room = usize::try_from(max).unwrap_or(0).saturating_sub(1);
    let end = text.floor_char_boundary(room);
    if max > 0 {
        put(c, out, &[text[..end].as_bytes(), b"\0"].concat())?;
    }
    Ok(())
}
/// Count work done on the host, and give others a turn when it was much. Slices only count the
/// program's own instructions.
async fn pay(c: &mut Ctx<'_>, work: u32) {
    let state = c.data_mut();
    state.work += work;
    if state.work >= HOST_WORK {
        state.work = 0;
        let mut waited = false;
        std::future::poll_fn(|_| {
            if std::mem::replace(&mut waited, true) {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
    }
}
fn strings(c: &mut Ctx, mut at: i32) -> Result<Vec<Vec<u8>>> {
    let (mut out, mut size) = (Vec::new(), 0);
    loop {
        let p = int(c, at)?;
        if p == 0 {
            return Ok(out);
        }
        let text = cstr(c, p)?;
        size += text.len();
        ensure!(out.len() < 1024 && size < 256 * 1024, "too many arguments");
        out.push(text);
        at += 4;
    }
}
/// Asyncify's own functions do no more than this.
fn asyncify(c: &mut Ctx, state: i32, stack: Option<i32>) -> Result<()> {
    for (name, value) in [
        ("__asyncify_state", Some(state)),
        ("__asyncify_data", stack),
    ] {
        let global = c.get_export(name).and_then(Extern::into_global);
        if let Some(value) = value {
            let global = global.ok_or_else(|| format_err!("no {name}"))?;
            global.set(&mut *c, Val::I32(value))?;
        }
    }
    Ok(())
}
const NORMAL: i32 = 0;
const UNWINDING: i32 = 1;
const REWINDING: i32 = 2;

/// Ctrl+C came while the process computed. dash checks a flag wherever it is safe to abandon a
/// command; other programs find the signal at their next call.
fn pass_interrupt(c: &mut Ctx) -> Result<()> {
    let pid = c.data().pid;
    {
        let mut k = c.data().kernel.borrow();
        let entry = k.table.get_mut(&pid);
        if !entry.is_some_and(|e| std::mem::take(&mut e.interrupt)) {
            return Ok(());
        }
    }
    if let Some(flag) = c.get_export("intpending").and_then(Extern::into_global) {
        if let Some(entry) = c.data().kernel.borrow().table.get_mut(&pid) {
            entry.pending &= !(1 << SIGINT);
        }
        let at = flag.get(&mut *c).i32().unwrap_or(0);
        put(c, at, &1i32.to_le_bytes())?;
    }
    Ok(())
}
/// First call: unwind to the host with `action`. Second call, while rewinding: its result.
fn suspend(c: &mut Ctx, action: Action) -> Result<i32> {
    if let Some(value) = c.data_mut().resume.take() {
        asyncify(c, NORMAL, None)?;
        return Ok(value);
    }
    pass_interrupt(c)?;
    c.data_mut().action = Some(action);
    let stack = c.data().stack;
    asyncify(c, UNWINDING, Some(stack))?;
    Ok(0)
}
/// Finish a call that may have to wait: at once if possible, else by suspending.
fn blocking(c: &mut Ctx, action: Action) -> Result<i32> {
    if c.data().resume.is_none() {
        pass_interrupt(c)?;
        let (kernel, pid) = (c.data().kernel.clone(), c.data().pid);
        if kernel.borrow().signalled(pid) {
            return Ok(-EINTR);
        }
        let m = memory(c)?;
        if let Some(reply) = poll(&kernel, pid, action, m.data_mut(&mut *c))? {
            return Ok(reply);
        }
    }
    suspend(c, action)
}
/// Try a waiting call against the kernel.
fn poll(kernel: &Locked<Kernel>, pid: i32, action: Action, mem: &mut [u8]) -> Result<Reply> {
    let mut k = kernel.borrow();
    let bad = || format_err!("bad pointer");
    let span = |at: i32, len: i32| {
        let at = at as u32 as usize;
        at..at.saturating_add(len as u32 as usize)
    };
    Ok(match action {
        Action::Read(fd, at, len) => {
            let mut out = Vec::new();
            let target = mem.get_mut(span(at, len)).ok_or_else(bad)?;
            let reply = k.read(pid, fd, target.len(), &mut out);
            target[..out.len()].copy_from_slice(&out);
            reply
        }
        Action::Write(fd, at, len) => {
            let reply = k.write(pid, fd, mem.get(span(at, len)).ok_or_else(bad)?);
            if reply == Some(-EPIPE) {
                bail!(Leave::Exit(SIGPIPE));
            }
            reply
        }
        Action::Wait(status, which) => match k.wait(pid, which) {
            Some(Ok((child, code))) => {
                if status != 0 {
                    let to = mem.get_mut(span(status, 4)).ok_or_else(bad)?;
                    to.copy_from_slice(&code.to_le_bytes());
                }
                Some(child)
            }
            Some(Err(e)) => Some(-e),
            None => None,
        },
        Action::Suspend => {
            let mut children = k.table.values().filter(|e| e.parent == pid).peekable();
            let none = children.peek().is_none();
            (none || children.any(|e| e.status.is_some())).then_some(0)
        }
        Action::Sleep(until) => (k.now() >= until).then_some(0),
        Action::Ready(fd, until) => match k.ready(pid, fd) {
            Ok(true) => Some(1),
            Ok(false) => until.filter(|t| k.now() >= *t).map(|_| 0),
            Err(e) => Some(-e),
        },
        Action::Setjmp(_) | Action::Longjmp(..) | Action::Fork => None,
    })
}

/// `execve`: what to run, following a script's `#!` line. `Err` is an errno.
fn resolve(k: &Kernel, path: &str, mut args: Vec<Vec<u8>>, env: Vec<Vec<u8>>) -> Result<Exec, i32> {
    let (mode, _) = k.stat(path)?;
    if mode & 0o100000 == 0 {
        return Err(EACCES);
    }
    if let Some(name) = path.strip_prefix("/bin/") {
        let name = name.as_bytes().to_vec();
        if args.is_empty() {
            args.push(name);
        } else {
            args[0] = name;
        }
        return Ok(Exec { args, env });
    }
    // Anything without a `#!` line is left to dash, which runs it itself.
    let text = k.script(path)?;
    let line = text.split(|&b| b == b'\n').next().unwrap_or(&[]);
    let line = line.strip_prefix(b"#!").ok_or(ENOEXEC)?;
    let line = String::from_utf8_lossy(line).into_owned();
    let mut words = line.trim().splitn(2, [' ', '\t']);
    let program = words.next().unwrap_or_default();
    let mut option = words.next().map(str::trim).filter(|o| !o.is_empty());
    let mut name = program.rsplit('/').next().unwrap_or_default();
    if name == "env" {
        name = option.take().unwrap_or_default();
    }
    if programs::find(name).is_none() {
        return Err(ENOENT);
    }
    let head = [Some(name), option, Some(path)];
    let head = head.into_iter().flatten().map(|a| a.as_bytes().to_vec());
    let args = head.chain(args.into_iter().skip(1)).collect();
    Ok(Exec { args, env })
}

pub fn linker(engine: &Engine) -> Result<Linker<State>> {
    let mut l = Linker::new(engine);
    /// Define `os.$name`: what it counts as, and its answer.
    macro_rules! call {
        ($name:literal, $work:expr, |$c:ident $(, $arg:ident)*| $body:expr) => {
            l.func_wrap_async("os", $name, |mut $c: Ctx<'_>, ($($arg,)*): ($(call!(@int $arg),)*)| {
                Box::new(async move {
                    pay(&mut $c, $work).await;
                    let answer: Result<i32> = $body;
                    answer
                })
            })?;
        };
        (@int $arg:ident) => { i32 };
    }
    /// The same, answered by the kernel for this process.
    macro_rules! kernel {
        ($name:literal, $work:expr, |$k:ident, $pid:ident $(, $arg:ident)*| $body:expr) => {
            call!($name, $work, |c $(, $arg)*| {
                let ($pid, kernel) = (c.data().pid, c.data().kernel.clone());
                #[allow(unused_mut, reason = "some calls only read")]
                let mut $k = kernel.borrow();
                Ok($body)
            });
        };
    }
    call!("setjmp", 5, |c, buf| suspend(&mut c, Action::Setjmp(buf)));
    call!("fork", 100, |c| suspend(&mut c, Action::Fork));
    call!("suspend", 1, |c| blocking(&mut c, Action::Suspend));
    call!("sleep", 1, |c, ms| {
        let until = c.data().kernel.borrow().now() + i64::from(ms.max(0));
        // Always give way, so that `sleep(0)` in a loop is not a busy loop.
        suspend(&mut c, Action::Sleep(until))
    });
    call!("ready", 1, |c, fd, ms| {
        let now = c.data().kernel.borrow().now();
        let until = (ms >= 0).then(|| now + i64::from(ms));
        blocking(&mut c, Action::Ready(fd, until))
    });
    call!("read", 5, |c, fd, p, n| blocking(
        &mut c,
        Action::Read(fd, p, n)
    ));
    call!("write", FILE_WORK, |c, fd, p, n| blocking(
        &mut c,
        Action::Write(fd, p, n)
    ));
    call!("wait", 1, |c, status, flags, which| {
        let action = Action::Wait(status, which);
        if flags & 1 == 0 {
            blocking(&mut c, action)
        } else {
            let (kernel, pid) = (c.data().kernel.clone(), c.data().pid);
            let m = memory(&mut c)?;
            Ok(poll(&kernel, pid, action, m.data_mut(&mut c))?.unwrap_or(0))
        }
    });
    kernel!("close", 1, |k, pid, fd| k.close(pid, fd));
    kernel!("dup", 1, |k, pid, fd, arg, mode| k.dup(pid, fd, arg, mode));
    kernel!("flags", 1, |k, pid, fd| k.flags(pid, fd));
    kernel!("seek", 1, |k, pid, fd, offset, whence| k
        .seek(pid, fd, offset, whence));
    kernel!("truncate", FILE_WORK, |k, pid, fd, len| k
        .truncate(pid, fd, len));
    kernel!("pending", 1, |k, pid| k.take_signal(pid));
    kernel!("tty_mode", 1, |k, pid, set| {
        if set >= 0 {
            k.terminal.set_mode(set, pid);
        }
        k.terminal.mode()
    });
    kernel!("tty_size", 1, |k, _pid| {
        let (rows, cols) = k.terminal.size();
        i32::from(rows) << 16 | i32::from(cols)
    });
    kernel!("signal", 1, |k, pid, signal, action| {
        if let Some(entry) = k.table.get_mut(&pid) {
            match signal {
                SIGINT => {
                    entry.on_interrupt = match action {
                        0 => Handling::Default,
                        1 => Handling::Ignore,
                        _ => Handling::Handle,
                    }
                }
                SIGWINCH => entry.on_resize = action > 1,
                _ => {}
            }
        }
        0
    });
    call!("getpid", 1, |c| Ok(c.data().pid));
    call!("open", FILE_WORK, |c, p, flags| {
        let path = path(&mut c, p)?;
        Ok(c.data().kernel.borrow().open(c.data().pid, &path, flags))
    });
    call!("mkdir", FILE_WORK, |c, p| {
        let path = path(&mut c, p)?;
        Ok(c.data().kernel.borrow().mkdir(&path))
    });
    call!("unlink", FILE_WORK, |c, p, directory| {
        let path = path(&mut c, p)?;
        Ok(c.data().kernel.borrow().unlink(&path, directory != 0))
    });
    call!("rename", HOST_WORK / 2, |c, from, to| {
        let (from, to) = (path(&mut c, from)?, path(&mut c, to)?);
        Ok(c.data().kernel.borrow().rename(&from, &to))
    });
    call!("kill", 5, |c, pid, signal| {
        if pid == c.data().pid && (1..32).contains(&signal) {
            Err(Leave::Exit(signal).into())
        } else {
            Ok(c.data().kernel.borrow().kill(pid, signal))
        }
    });
    call!("fdpath", 2, |c, fd, out, max| {
        let found = c.data().kernel.borrow().path_of(c.data().pid, fd);
        match found {
            Ok(path) if path.len() < usize::try_from(max).unwrap_or(0) => {
                put(&mut c, out, &[path.as_bytes(), b"\0"].concat())?;
                Ok(0)
            }
            Ok(_) => Ok(-EINVAL),
            Err(e) => Ok(-e),
        }
    });
    call!("pipe", 2, |c, p| {
        let ends = c.data().kernel.borrow().pipe(c.data().pid);
        match ends {
            Ok(ends) => {
                put(&mut c, p, &ends.map(i32::to_le_bytes).concat())?;
                Ok(0)
            }
            Err(e) => Ok(-e),
        }
    });
    call!("stat", 5, |c, p, fd, out| {
        let path = path(&mut c, p)?;
        let found = {
            let k = c.data().kernel.borrow();
            if fd >= 0 {
                k.stat_fd(c.data().pid, fd)
            } else {
                k.stat(&path)
            }
        };
        match found {
            Ok((mode, size)) => {
                put(
                    &mut c,
                    out,
                    &[mode.to_le_bytes(), size.to_le_bytes()].concat(),
                )?;
                Ok(0)
            }
            Err(e) => Ok(-e),
        }
    });
    call!("readdir", 20, |c, p, index, out, max| {
        let path = path(&mut c, p)?;
        let names = c.data().kernel.borrow().list(&path);
        let name = names.into_iter().nth(index as u32 as usize);
        match name.filter(|n| n.len() < usize::try_from(max).unwrap_or(0)) {
            Some(name) => {
                put(&mut c, out, &[name.as_bytes(), b"\0"].concat())?;
                Ok(1)
            }
            None => Ok(0),
        }
    });
    // For `/bin/recover`: 1 for a lost disk and 2 for another one, with a line about it. Below 0
    // starts over and says how many there are. An error comes with its text.
    call!("disk", HOST_WORK / 4, |c, index, out, max| {
        let found = {
            let mut k = c.data().kernel.borrow();
            match (k.disks.as_mut(), usize::try_from(index)) {
                (None, _) => Err(NO_DISKS.into()),
                (Some(disks), Ok(index)) => disks
                    .describe(index)
                    .map(|(lost, line)| (if lost { 1 } else { 2 }, line)),
                (Some(disks), Err(_)) => disks.list().map(|n| {
                    let count = n.and_then(|n| i32::try_from(n).ok());
                    (count.unwrap_or(-EAGAIN), String::new())
                }),
            }
        };
        let (answer, text) = found.unwrap_or_else(|e| (-EIO, e));
        say(&mut c, out, max, &text)?;
        Ok(answer)
    });
    call!("recover", HOST_WORK, |c, name, dir, out, max| {
        let (name, dir) = (path(&mut c, name)?, path(&mut c, dir)?);
        let done = c.data().kernel.borrow().recover(&name, &dir);
        match done {
            Ok(()) => Ok(0),
            Err(e) => {
                say(&mut c, out, max, &e)?;
                Ok(-EIO)
            }
        }
    });
    call!("execve", FILE_WORK, |c, p, argv, env, cwd| {
        let (path, cwd) = (path(&mut c, p)?, cstr(&mut c, cwd)?);
        let args = strings(&mut c, argv)?;
        let mut env = strings(&mut c, env)?;
        env.push([b"COMPUTER_CWD=", &cwd[..]].concat());
        let found = resolve(&c.data().kernel.borrow(), &path, args, env);
        match found {
            Ok(exec) => Err(Leave::Exec(exec).into()),
            Err(e) => Ok(-e),
        }
    });
    l.func_wrap("os", "longjmp", |mut c: Ctx, buf: i32, v: i32| {
        suspend(&mut c, Action::Longjmp(buf, v)).map(drop)
    })?;
    l.func_wrap("os", "exit", |code: i32| -> Result<()> {
        Err(Leave::Exit((code & 255) << 8).into())
    })?;
    l.func_wrap("os", "clock", |c: Ctx, realtime: i32| {
        if realtime != 0 {
            Kernel::realtime()
        } else {
            c.data().kernel.borrow().now()
        }
    })?;
    l.func_wrap("os", "random", |mut c: Ctx, p: i32, n: i32| {
        ensure!((0..=65536).contains(&n), "too much randomness");
        let mut data = vec![0; n as usize];
        getrandom::fill(&mut data).map_err(|e| format_err!("{e}"))?;
        put(&mut c, p, &data)
    })?;
    const WASI: &str = "wasi_snapshot_preview1";
    l.func_wrap(WASI, "proc_exit", |code: i32| -> Result<()> {
        Err(Leave::Exit((code & 255) << 8).into())
    })?;
    for (get, sizes, env) in [
        ("args_get", "args_sizes_get", false),
        ("environ_get", "environ_sizes_get", true),
    ] {
        let list = move |s: &State| {
            if env {
                s.exec.env.clone()
            } else {
                s.exec.args.clone()
            }
        };
        l.func_wrap(WASI, sizes, move |mut c: Ctx, count: i32, size: i32| {
            let v = list(c.data());
            let bytes: i32 = v.iter().map(|a| a.len() as i32 + 1).sum();
            put(&mut c, count, &(v.len() as i32).to_le_bytes())?;
            put(&mut c, size, &bytes.to_le_bytes())?;
            Ok(0)
        })?;
        l.func_wrap(WASI, get, move |mut c: Ctx, mut ptrs: i32, mut buf: i32| {
            for a in list(c.data()) {
                put(&mut c, ptrs, &buf.to_le_bytes())?;
                put(&mut c, buf, &[&a[..], b"\0"].concat())?;
                ptrs += 4;
                buf += a.len() as i32 + 1;
            }
            Ok(0)
        })?;
    }
    // What is left of wasi-libc's own files: `fdopen` asks for flags, the rest is never needed.
    l.func_wrap(WASI, "fd_fdstat_get", |mut c: Ctx, _: i32, out: i32| {
        put(&mut c, out, &[0; 24])?;
        Ok(0)
    })?;
    l.func_wrap(WASI, "fd_prestat_get", |_: i32, _: i32| EBADF)?;
    l.func_wrap(WASI, "fd_prestat_dir_name", |_: i32, _: i32, _: i32| EBADF)?;
    l.func_wrap(WASI, "fd_tell", |_: i32, _: i32| EBADF)?;
    l.func_wrap(
        WASI,
        "path_open",
        |_: i32, _: i32, _: i32, _: i32, _: i32, _: i64, _: i64, _: i32, _: i32| EBADF,
    )?;
    Ok(l)
}

/// What every process of a computer needs.
#[derive(Clone)]
pub struct Host {
    pub kernel: Arc<Locked<Kernel>>,
    pub linker: Arc<Linker<State>>,
    pub memory_used: Arc<AtomicUsize>,
}

/// An unwound call stack: its bytes and the C stack pointer.
#[derive(Clone)]
struct Saved {
    frames: Vec<u8>,
    sp: i32,
}
pub struct Wasm {
    store: Store<State>,
    instance: Instance,
    module: usize,
    jumps: HashMap<i32, Saved>,
    pub waiting: Option<Action>,
}
type Turn = Pin<Box<dyn Future<Output = (Box<Wasm>, Result<()>)> + Send>>;
/// Between slices the future owns the instance; otherwise it is at hand.
pub enum Process {
    /// Its program is still being compiled for this server.
    Starting(Exec),
    Ready(Box<Wasm>),
    Computing(Turn),
}
pub enum Progress {
    Starting(Exec),
    /// Used up its slice.
    Computing(Turn),
    /// Did something and goes on.
    Moved(Box<Wasm>),
    /// Waits as before.
    Waiting(Box<Wasm>),
    Fork(Box<Wasm>),
    Left(Leave),
}

fn now<T>(future: impl Future<Output = Result<T>>) -> Result<T> {
    // These run far less than one slice.
    match pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(r) => r,
        Poll::Pending => Err(format_err!("did not finish at once")),
    }
}

impl Wasm {
    fn instantiate(host: &Host, pid: i32, module: usize, exec: Exec) -> Result<Self> {
        let code = programs::module(module).map_err(|e| format_err!("{e}"))?;
        let state = State {
            kernel: host.kernel.clone(),
            pid,
            exec,
            action: None,
            resume: None,
            stack: 0,
            memory: 0,
            last_growth: 0,
            work: 0,
            computer_used: host.memory_used.clone(),
        };
        let mut store = Store::new(code.engine(), state);
        store.limiter(|s| s);
        store.set_fuel(u64::MAX)?;
        store.fuel_async_yield_interval(Some(SLICE))?;
        let instance = now(host.linker.instantiate_async(&mut store, code))?;
        Ok(Self {
            store,
            instance,
            module,
            jumps: HashMap::new(),
            waiting: None,
        })
    }
    pub fn start(host: &Host, pid: i32, exec: Exec) -> Result<Box<Self>> {
        let name = exec.args.first().map(|a| String::from_utf8_lossy(a));
        let module = name.and_then(|n| programs::find(&n));
        let module = module.ok_or_else(|| format_err!("no such program"))?;
        let mut p = Self::instantiate(host, pid, module, exec)?;
        let malloc = p
            .instance
            .get_typed_func::<i32, i32>(&mut p.store, "malloc")?;
        let stack = now(malloc.call_async(&mut p.store, STACK_BYTES + 8))?;
        ensure!(stack != 0, "out of memory");
        p.store.data_mut().stack = stack;
        let ends = [stack + 8, stack + 8 + STACK_BYTES];
        p.write(stack, &ends.map(i32::to_le_bytes).concat())?;
        Ok(Box::new(p))
    }
    fn memory(&mut self) -> Result<Memory> {
        let memory = self.instance.get_memory(&mut self.store, "memory");
        memory.ok_or_else(|| format_err!("no memory"))
    }
    fn write(&mut self, at: i32, data: &[u8]) -> Result<()> {
        let m = self.memory()?;
        Ok(m.write(&mut self.store, at as usize, data)?)
    }
    fn global(&mut self, name: &str) -> Result<Global> {
        let global = self.instance.get_global(&mut self.store, name);
        global.ok_or_else(|| format_err!("no {name}"))
    }
    fn set(&mut self, name: &str, value: i32) -> Result<()> {
        self.global(name)?.set(&mut self.store, Val::I32(value))
    }
    fn save(&mut self) -> Result<Saved> {
        let at = self.store.data().stack as usize;
        let (m, sp) = (self.memory()?, self.global("__stack_pointer")?);
        let data = m.data(&self.store);
        let end = data.get(at..at + 4).and_then(|b| b.try_into().ok());
        let end = end.map_or(0, i32::from_le_bytes) as u32 as usize;
        let frames = data.get(at + 8..end);
        Ok(Saved {
            frames: frames.ok_or_else(|| format_err!("damaged stack"))?.to_vec(),
            sp: sp.get(&mut self.store).i32().unwrap_or(0),
        })
    }
    fn restore(&mut self, saved: &Saved) -> Result<()> {
        let at = self.store.data().stack;
        self.write(at + 8, &saved.frames)?;
        let end = at + 8 + saved.frames.len() as i32;
        self.write(at, &end.to_le_bytes())?;
        self.set("__stack_pointer", saved.sp)
    }
    /// Continue the suspended import with `value`.
    fn rewind(&mut self, value: i32) -> Result<()> {
        self.store.data_mut().resume = Some(value);
        let at = self.store.data().stack;
        self.set("__asyncify_data", at)?;
        self.set("__asyncify_state", REWINDING)
    }
    /// After `Progress::Fork`: the child as process `pid`.
    pub fn fork(&mut self, host: &Host, pid: i32) -> Result<Box<Self>> {
        let exec = self.store.data().exec.clone();
        let mut child = Self::instantiate(host, pid, self.module, exec)?;
        child.store.data_mut().stack = self.store.data().stack;
        let (from, to) = (self.memory()?, child.memory()?);
        let missing = from.size(&self.store).saturating_sub(to.size(&child.store));
        now(to.grow_async(&mut child.store, missing))?;
        let (from, to) = (from.data(&self.store), to.data_mut(&mut child.store));
        ensure!(from.len() == to.len(), "no such memory");
        to.copy_from_slice(from);
        let sp = self.global("__stack_pointer")?.get(&mut self.store);
        child.global("__stack_pointer")?.set(&mut child.store, sp)?;
        child.jumps = self.jumps.clone();
        child.rewind(0)?;
        Ok(Box::new(child))
    }
    /// The parent's side of `fork`.
    pub fn forked(&mut self, result: i32) -> Result<()> {
        self.rewind(result)
    }

    /// Answer the call this process waits in, if possible.
    fn answer(&mut self) -> Result<bool> {
        let Some(action) = self.waiting else {
            return Ok(true);
        };
        let (kernel, pid) = (self.store.data().kernel.clone(), self.store.data().pid);
        if kernel.borrow().signalled(pid) {
            self.waiting = None;
            self.rewind(-EINTR)?;
            return Ok(true);
        }
        let m = self.memory()?;
        match poll(&kernel, pid, action, m.data_mut(&mut self.store))? {
            None => Ok(false),
            Some(value) => {
                self.waiting = None;
                self.rewind(value)?;
                Ok(true)
            }
        }
    }
    /// The stack was unwound to the host: do what the process asked for.
    fn unwound(&mut self) -> Result<Option<Action>> {
        // `main` returned: normally `exit` is called instead.
        let Some(action) = self.store.data_mut().action.take() else {
            bail!(Leave::Exit(0));
        };
        self.set("__asyncify_state", NORMAL)?;
        match action {
            Action::Setjmp(buf) => {
                let saved = self.save()?;
                // Buffers on the C stack below its end belong to functions that returned.
                self.jumps
                    .retain(|&at, _| at >= C_STACK_BYTES || at >= saved.sp);
                let held: usize = self.jumps.values().map(|s| s.frames.len()).sum();
                ensure!(held + saved.frames.len() <= JUMP_BYTES, "too deep");
                self.jumps.insert(buf, saved);
                self.rewind(0)?;
            }
            Action::Longjmp(buf, value) => {
                let saved = self.jumps.get(&buf).cloned();
                self.restore(&saved.ok_or_else(|| format_err!("longjmp without setjmp"))?)?;
                self.rewind(if value == 0 { 1 } else { value })?;
            }
            Action::Fork => {}
            waiting => self.waiting = Some(waiting),
        }
        Ok(Some(action))
    }
}

impl Process {
    /// It waits for something, rather than computing.
    pub fn waits(&self) -> bool {
        matches!(self, Self::Ready(p) if p.waiting.is_some())
    }
    /// Run for at most one slice.
    pub fn step(self) -> Progress {
        let mut turn = match self {
            Process::Computing(turn) => turn,
            Process::Starting(exec) => return Progress::Starting(exec),
            Process::Ready(mut p) => match p.answer() {
                Ok(false) => return Progress::Waiting(p),
                Ok(true) => Box::pin(async move {
                    let result = async {
                        let start = p
                            .instance
                            .get_typed_func::<(), ()>(&mut p.store, "_start")?;
                        start.call_async(&mut p.store, ()).await
                    }
                    .await;
                    (p, result)
                }),
                Err(e) => return Progress::left(e),
            },
        };
        match turn.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Pending => Progress::Computing(turn),
            Poll::Ready((mut p, result)) => match result.and_then(|()| p.unwound()) {
                Ok(Some(Action::Fork)) => Progress::Fork(p),
                Ok(_) => Progress::Moved(p),
                Err(e) => Progress::left(e),
            },
        }
    }
}
impl Progress {
    fn left(e: Error) -> Self {
        match e.downcast::<Leave>() {
            Ok(leave) => Self::Left(leave),
            // A trap: bad memory access, stack overflow, out of memory.
            Err(_) => Self::Left(Leave::Exit(SIGCRASH)),
        }
    }
}
