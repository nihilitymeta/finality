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
    computer_used: Arc<AtomicUsize>,
    root: bool,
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
        Ok(true)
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
fn path(c: &mut Ctx, at: i32) -> Result<String> {
    Ok(String::from_utf8_lossy(&cstr(c, at)?).into_owned())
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

/// The login shell computes and Ctrl+C was typed: dash checks this flag wherever it is safe to
/// abandon a command.
fn pass_interrupt(c: &mut Ctx) -> Result<()> {
    if !c.data().root || !std::mem::take(&mut c.data().kernel.borrow().interrupt) {
        return Ok(());
    }
    if let Some(flag) = c.get_export("intpending").and_then(Extern::into_global) {
        let at = flag.get(&mut *c).unwrap_i32();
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
    let text = k.fs.read(path).map_err(errno)?;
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
    /// A call answered by the kernel alone.
    macro_rules! simple {
        ($l:ident, $name:literal, |$k:ident, $pid:ident $(, $arg:ident)*| $body:expr) => {
            $l.func_wrap("os", $name, |c: Ctx $(, $arg: i32)*| -> i32 {
                let ($pid, kernel) = (c.data().pid, c.data().kernel.clone());
                #[allow(unused_mut, reason = "some calls only read")]
                let mut $k = kernel.borrow();
                $body
            })?;
        };
    }
    /// The same with one path first.
    macro_rules! on_path {
        ($l:ident, $name:literal, |$k:ident, $pid:ident, $path:ident $(, $arg:ident)*| $body:expr) => {
            $l.func_wrap("os", $name, |mut c: Ctx, p: i32 $(, $arg: i32)*| -> Result<i32> {
                let $path = path(&mut c, p)?;
                let ($pid, kernel) = (c.data().pid, c.data().kernel.clone());
                let mut $k = kernel.borrow();
                let _ = $pid;
                Ok($body)
            })?;
        };
    }
    let mut l = Linker::new(engine);
    l.func_wrap("os", "setjmp", |mut c: Ctx, buf: i32| {
        suspend(&mut c, Action::Setjmp(buf))
    })?;
    l.func_wrap("os", "longjmp", |mut c: Ctx, buf: i32, v: i32| {
        suspend(&mut c, Action::Longjmp(buf, v)).map(drop)
    })?;
    l.func_wrap("os", "fork", |mut c: Ctx| suspend(&mut c, Action::Fork))?;
    l.func_wrap("os", "suspend", |mut c: Ctx| {
        blocking(&mut c, Action::Suspend)
    })?;
    l.func_wrap("os", "sleep", |mut c: Ctx, ms: i32| {
        let until = c.data().kernel.borrow().now() + i64::from(ms.max(0));
        // Always give way, so that `sleep(0)` in a loop is not a busy loop.
        suspend(&mut c, Action::Sleep(until))
    })?;
    l.func_wrap("os", "read", |mut c: Ctx, fd: i32, p: i32, n: i32| {
        blocking(&mut c, Action::Read(fd, p, n))
    })?;
    l.func_wrap("os", "write", |mut c: Ctx, fd: i32, p: i32, n: i32| {
        blocking(&mut c, Action::Write(fd, p, n))
    })?;
    l.func_wrap(
        "os",
        "wait",
        |mut c: Ctx, status: i32, flags: i32, which: i32| {
            let action = Action::Wait(status, which);
            if flags & 1 == 0 {
                return blocking(&mut c, action);
            }
            let (kernel, pid) = (c.data().kernel.clone(), c.data().pid);
            let m = memory(&mut c)?;
            Ok(poll(&kernel, pid, action, m.data_mut(&mut c))?.unwrap_or(0))
        },
    )?;
    on_path!(l, "open", |k, pid, path, flags| k.open(pid, &path, flags));
    on_path!(l, "mkdir", |k, pid, path| k.mkdir(&path));
    on_path!(l, "unlink", |k, pid, path, dir| k.unlink(&path, dir != 0));
    simple!(l, "close", |k, pid, fd| k.close(pid, fd));
    simple!(l, "dup", |k, pid, fd, arg, mode| k.dup(pid, fd, arg, mode));
    simple!(l, "seek", |k, pid, fd, offset, whence| k
        .seek(pid, fd, offset, whence));
    simple!(l, "truncate", |k, pid, fd, len| k.truncate(pid, fd, len));
    simple!(l, "getpid", |_k, pid| pid);
    l.func_wrap("os", "ignore", |c: Ctx, signal: i32, ignored: i32| {
        let mut k = c.data().kernel.borrow();
        if let Some(entry) = k.table.get_mut(&c.data().pid)
            && signal == SIGINT
        {
            entry.ignores_int = ignored != 0;
        }
    })?;
    l.func_wrap("os", "kill", |c: Ctx, pid: i32, signal: i32| {
        if pid == c.data().pid && signal != 0 {
            bail!(Leave::Exit(signal & 127));
        }
        Ok(c.data().kernel.borrow().kill(pid, signal))
    })?;
    l.func_wrap("os", "rename", |mut c: Ctx, from: i32, to: i32| {
        let (from, to) = (path(&mut c, from)?, path(&mut c, to)?);
        Ok(c.data().kernel.borrow().rename(&from, &to))
    })?;
    l.func_wrap("os", "fdpath", |mut c: Ctx, fd: i32, out: i32, max: i32| {
        let found = c.data().kernel.borrow().path_of(c.data().pid, fd);
        match found {
            Ok(path) if path.len() < max as usize => {
                put(&mut c, out, &[path.as_bytes(), b"\0"].concat())?;
                Ok(0)
            }
            Ok(_) => Ok(-EINVAL),
            Err(e) => Ok(-e),
        }
    })?;
    l.func_wrap("os", "pipe", |mut c: Ctx, p: i32| {
        let ends = c.data().kernel.borrow().pipe(c.data().pid);
        if let Some(&e) = ends.iter().find(|e| **e < 0) {
            return Ok(e);
        }
        put(&mut c, p, &ends.map(i32::to_le_bytes).concat())?;
        Ok(0)
    })?;
    l.func_wrap("os", "stat", |mut c: Ctx, p: i32, fd: i32, out: i32| {
        let path = path(&mut c, p)?;
        let found = {
            let k = c.data().kernel.borrow();
            if fd >= 0 {
                k.stat_fd(c.data().pid, fd)
            } else {
                k.stat(&path)
            }
        };
        Ok(match found {
            Ok((mode, size)) => {
                let info = [mode.to_le_bytes(), size.to_le_bytes()].concat();
                put(&mut c, out, &info)?;
                0
            }
            Err(e) => -e,
        })
    })?;
    l.func_wrap(
        "os",
        "readdir",
        |mut c: Ctx, p: i32, index: i32, out: i32, max: i32| {
            let path = path(&mut c, p)?;
            let names = c.data().kernel.borrow().list(&path);
            let name = names.into_iter().nth(index as u32 as usize);
            let Some(name) = name.filter(|n| n.len() < max as usize) else {
                return Ok(0);
            };
            put(&mut c, out, &[name.as_bytes(), b"\0"].concat())?;
            Ok(1)
        },
    )?;
    l.func_wrap(
        "os",
        "execve",
        |mut c: Ctx, p: i32, argv: i32, env: i32, cwd: i32| {
            let (path, cwd) = (path(&mut c, p)?, cstr(&mut c, cwd)?);
            let args = strings(&mut c, argv)?;
            let mut env = strings(&mut c, env)?;
            env.push([b"COMPUTER_CWD=", &cwd[..]].concat());
            let found = resolve(&c.data().kernel.borrow(), &path, args, env);
            match found {
                Ok(exec) => Err(Leave::Exec(exec).into()),
                Err(e) => Ok(-e),
            }
        },
    )?;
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
    /// Deliver an interrupt to the waiting call.
    pub signal: bool,
}
type Turn = Pin<Box<dyn Future<Output = (Box<Wasm>, Result<()>)> + Send>>;
/// Between slices the future owns the instance; otherwise it is at hand.
pub enum Process {
    Ready(Box<Wasm>),
    Computing(Turn),
}
pub enum Progress {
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
    fn instantiate(host: &Host, pid: i32, root: bool, module: usize, exec: Exec) -> Result<Self> {
        let code = programs::module(module).map_err(|e| format_err!("{e}"))?;
        let state = State {
            kernel: host.kernel.clone(),
            pid,
            exec,
            action: None,
            resume: None,
            stack: 0,
            memory: 0,
            computer_used: host.memory_used.clone(),
            root,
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
            signal: false,
        })
    }
    pub fn start(host: &Host, pid: i32, root: bool, exec: Exec) -> Result<Box<Self>> {
        let name = exec.args.first().map(|a| String::from_utf8_lossy(a));
        let module = name.and_then(|n| programs::find(&n));
        let module = module.ok_or_else(|| format_err!("no such program"))?;
        let mut p = Self::instantiate(host, pid, root, module, exec)?;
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
            sp: sp.get(&mut self.store).unwrap_i32(),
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
        let mut child = Self::instantiate(host, pid, false, self.module, exec)?;
        child.store.data_mut().stack = self.store.data().stack;
        let (from, to) = (self.memory()?, child.memory()?);
        let missing = from.size(&self.store) - to.size(&child.store);
        now(to.grow_async(&mut child.store, missing))?;
        to.data_mut(&mut child.store)
            .copy_from_slice(from.data(&self.store));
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
        if std::mem::take(&mut self.signal) && self.waiting.take().is_some() {
            self.rewind(-EINTR)?;
        }
        let Some(action) = self.waiting else {
            return Ok(true);
        };
        let (kernel, pid) = (self.store.data().kernel.clone(), self.store.data().pid);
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
    /// Run for at most one slice.
    pub fn step(self) -> Progress {
        let mut turn = match self {
            Process::Computing(turn) => turn,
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
