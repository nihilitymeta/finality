//! dash, the Debian Almquist shell, as sandboxed WebAssembly processes over a virtual disk.
//! See README.md.
//!
//! Every process is its own wasm instance. When it must wait, or calls `fork`, `setjmp` or
//! `longjmp`, asyncify unwinds its call stack into its own memory and returns to the host, which
//! later rewinds it: `fork` copies that memory into a second instance and rewinds both.
use finality_vfs::{Error as FsError, Filesystem};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::rc::{Rc, Weak};
use wasmtime::*;

mod tools;
mod worker;
pub use worker::{Computers, Event, available};

// wasi-libc's errno values.
const EACCES: i32 = 2;
const EBADF: i32 = 8;
const ECHILD: i32 = 12;
const EEXIST: i32 = 20;
const EFBIG: i32 = 22;
const EISDIR: i32 = 31;
const EMFILE: i32 = 33;
const ENOENT: i32 = 44;
const ENOEXEC: i32 = 45;
const EAGAIN: i32 = 6;
const ENOTDIR: i32 = 54;
const EINTR: i32 = 27;
const EINVAL: i32 = 28;

const PIPE_BYTES: usize = 64 * 1024;
const MAX_FDS: usize = 64;
const MAX_TABLE: usize = 64;
/// Room for an unwound call stack, in each process's own memory.
const STACK_BYTES: i32 = 64 * 1024;

#[derive(Clone, Copy)]
pub struct Limits {
    /// Wasm instructions one typed line may use, over all its processes. After three quarters
    /// the command is interrupted; at the end the shell is restarted.
    pub fuel: u64,
    pub memory: usize,
    pub processes: usize,
    pub output: usize,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            fuel: 200_000_000,
            memory: 2 << 20,
            processes: 10,
            output: 64 * 1024,
        }
    }
}

struct Open {
    path: String,
    offset: usize,
    flags: i32,
}
#[derive(Default)]
struct Pipe {
    data: VecDeque<u8>,
    reader: Weak<Desc>,
    writer: Weak<Desc>,
}
enum Desc {
    Terminal,
    Null,
    File(RefCell<Open>),
    PipeRead(Rc<RefCell<Pipe>>),
    PipeWrite(Rc<RefCell<Pipe>>),
}
#[derive(Clone)]
struct Fd {
    desc: Rc<Desc>,
    cloexec: bool,
}
type Fds = BTreeMap<i32, Fd>;

/// What the processes of one computer share.
struct Kernel {
    fs: Filesystem,
    input: VecDeque<u8>,
    eof: bool,
    output: Vec<u8>,
    limits: Limits,
    /// Every live or unreaped process: parent, descriptors, exit status.
    table: BTreeMap<i32, Entry>,
    clock: i64,
    /// The current line used up its time: only the login shell may finish.
    late: bool,
    /// The player was told so.
    noted: bool,
}
struct Entry {
    parent: i32,
    fds: Fds,
    status: Option<i32>,
}
/// `None`: the call must wait.
type Reply = Option<i32>;

impl Kernel {
    fn live(&self) -> usize {
        self.table.values().filter(|e| e.status.is_none()).count()
    }
    /// A message from the computer itself, even when the output is full.
    fn print(&mut self, text: &str) {
        self.output.extend_from_slice(text.as_bytes());
    }
    fn desc(&self, pid: i32, fd: i32) -> Option<Rc<Desc>> {
        self.table[&pid].fds.get(&fd).map(|f| f.desc.clone())
    }
    fn read(&mut self, pid: i32, fd: i32, max: usize, out: &mut Vec<u8>) -> Reply {
        let Some(desc) = self.desc(pid, fd) else {
            return Some(-EBADF);
        };
        let (queue, closed) = match &*desc {
            Desc::Null => return Some(0),
            Desc::PipeWrite(_) => return Some(-EBADF),
            Desc::File(open) => {
                let mut open = open.borrow_mut();
                let Ok(data) = self.fs.read(&open.path) else {
                    return Some(-ENOENT);
                };
                let rest = data.get(open.offset..).unwrap_or(&[]);
                let n = rest.len().min(max);
                out.extend_from_slice(&rest[..n]);
                open.offset += n;
                return Some(n as i32);
            }
            Desc::Terminal => {
                // A terminal hands over one line at a time.
                let line = self
                    .input
                    .iter()
                    .position(|&b| b == b'\n')
                    .map_or(self.input.len(), |i| i + 1);
                if line == 0 {
                    return self.eof.then_some(0);
                }
                let n = line.min(max);
                out.extend(self.input.drain(..n));
                return Some(n as i32);
            }
            Desc::PipeRead(pipe) => {
                let mut pipe = pipe.borrow_mut();
                let n = pipe.data.len().min(max);
                out.extend(pipe.data.drain(..n));
                (n, pipe.writer.strong_count() == 0)
            }
        };
        if queue > 0 || closed || max == 0 {
            Some(queue as i32)
        } else {
            None
        }
    }
    fn write(&mut self, pid: i32, fd: i32, data: &[u8]) -> Reply {
        let Some(desc) = self.desc(pid, fd) else {
            return Some(-EBADF);
        };
        match &*desc {
            Desc::Null => {}
            Desc::PipeRead(_) => return Some(-EBADF),
            Desc::Terminal => {
                let room = self.limits.output.saturating_sub(self.output.len());
                self.output.extend_from_slice(&data[..data.len().min(room)]);
            }
            Desc::File(open) => {
                let mut open = open.borrow_mut();
                if open.flags & 3 == 0 {
                    return Some(-EBADF);
                }
                let mut file = self
                    .fs
                    .read(&open.path)
                    .map(<[u8]>::to_vec)
                    .unwrap_or_default();
                if open.flags & 0x400 != 0 {
                    open.offset = file.len();
                }
                let end = open.offset + data.len();
                if end > finality_vfs::MAX_FILE_BYTES {
                    return Some(-EFBIG);
                }
                file.resize(file.len().max(end), 0);
                file[open.offset..end].copy_from_slice(data);
                if let Err(e) = self.fs.write(&open.path, &file) {
                    return Some(-errno(e));
                }
                open.offset = end;
            }
            Desc::PipeWrite(pipe) => {
                let mut pipe = pipe.borrow_mut();
                if pipe.reader.strong_count() == 0 {
                    return Some(-64); // EPIPE; the caller is killed
                }
                let n = data.len().min(PIPE_BYTES - pipe.data.len());
                if n == 0 && !data.is_empty() {
                    return None;
                }
                pipe.data.extend(&data[..n]);
                return Some(n as i32);
            }
        }
        Some(data.len() as i32)
    }
    /// Mode and size.
    fn stat(&self, path: &str) -> Result<(i32, i32), i32> {
        const DIR: i32 = 0o040755;
        match path {
            "/dev/null" | "/dev/tty" => return Ok((0o020666, 0)),
            "/bin" | "/dev" => return Ok((DIR, 0)),
            _ => {}
        }
        if let Some(name) = path.strip_prefix("/bin/") {
            return if tools::exists(name) {
                Ok((0o100755, 0))
            } else {
                Err(ENOENT)
            };
        }
        match self.fs.read(path) {
            Ok(data) => Ok((0o100755, data.len() as i32)),
            Err(FsError::IsDirectory) => Ok((DIR, 0)),
            Err(e) => Err(errno(e)),
        }
    }
    fn open(&mut self, pid: i32, path: &str, flags: i32) -> i32 {
        let desc = match path {
            "/dev/null" => Desc::Null,
            "/dev/tty" => Desc::Terminal,
            _ => {
                let writes = flags & 3 != 0;
                match self.stat(path) {
                    Ok((mode, _)) if writes && mode & 0o040000 != 0 => return -EISDIR,
                    Ok(_) if flags & 0xC0 == 0xC0 => return -EEXIST,
                    Ok(_) if writes && path.starts_with("/bin/") => return -EACCES,
                    Ok(_) if writes && flags & 0x200 == 0 => {}
                    Ok(_) if !writes => {}
                    Err(ENOENT) if flags & 0x40 != 0 => {
                        let parent = &path[..path.rfind('/').unwrap_or(0)];
                        match self.stat(if parent.is_empty() { "/" } else { parent }) {
                            Ok((mode, _)) if mode & 0o040000 != 0 => {}
                            Ok(_) => return -ENOTDIR,
                            Err(e) => return -e,
                        }
                        if let Err(e) = self.fs.write(path, b"") {
                            return -errno(e);
                        }
                    }
                    Ok(_) => {
                        if let Err(e) = self.fs.write(path, b"") {
                            return -errno(e);
                        }
                    }
                    Err(e) => return -e,
                }
                Desc::File(RefCell::new(Open {
                    path: path.into(),
                    offset: 0,
                    flags,
                }))
            }
        };
        self.install(pid, Rc::new(desc), 0, false)
    }
    fn install(&mut self, pid: i32, desc: Rc<Desc>, from: i32, cloexec: bool) -> i32 {
        let fds = &mut self.table.get_mut(&pid).unwrap().fds;
        if fds.len() >= MAX_FDS || !(0..1024).contains(&from) {
            return -EMFILE;
        }
        let fd = (from..).find(|fd| !fds.contains_key(fd)).unwrap();
        fds.insert(fd, Fd { desc, cloexec });
        fd
    }
    fn pipe(&mut self, pid: i32) -> [i32; 2] {
        let pipe = Rc::new(RefCell::new(Pipe::default()));
        let reader = Rc::new(Desc::PipeRead(pipe.clone()));
        let writer = Rc::new(Desc::PipeWrite(pipe.clone()));
        pipe.borrow_mut().reader = Rc::downgrade(&reader);
        pipe.borrow_mut().writer = Rc::downgrade(&writer);
        [
            self.install(pid, reader, 0, false),
            self.install(pid, writer, 0, false),
        ]
    }
    /// Reap a finished child: its pid and status.
    fn wait(&mut self, pid: i32) -> Option<Result<(i32, i32), i32>> {
        let mut any = false;
        for (&child, entry) in &self.table {
            if entry.parent == pid {
                any = true;
                if let Some(status) = entry.status {
                    self.table.remove(&child);
                    return Some(Ok((child, status)));
                }
            }
        }
        if any { None } else { Some(Err(ECHILD)) }
    }
    fn exit(&mut self, pid: i32, status: i32) {
        for entry in self.table.values_mut().filter(|e| e.parent == pid) {
            entry.parent = 0;
        }
        if let Some(entry) = self.table.get_mut(&pid) {
            entry.fds.clear();
            entry.status = Some(status);
        }
        self.table
            .retain(|_, e| e.parent != 0 || e.status.is_none());
        // Finished background jobs nobody waited for: forget the oldest.
        while self.table.len() > MAX_TABLE {
            let old = self.table.iter().find(|(_, e)| e.status.is_some());
            let Some((&old, _)) = old else { break };
            self.table.remove(&old);
        }
    }
}
fn errno(e: FsError) -> i32 {
    match e {
        FsError::NotFound => ENOENT,
        FsError::IsDirectory => EISDIR,
        FsError::NotDirectory => ENOTDIR,
        FsError::LimitExceeded => EFBIG,
        _ => EINVAL,
    }
}

/// Why a process returned to the host.
#[derive(Clone)]
enum Action {
    Setjmp(i32),
    Longjmp(i32, i32),
    Fork,
    Read(i32, i32, i32),
    Write(i32, i32, i32),
    Wait(i32),
    Suspend,
}
/// Ends a wasm process from inside an import.
#[derive(Debug)]
enum Leave {
    Exit(i32),
    Exec(Vec<Vec<u8>>, Vec<Vec<u8>>, String),
}
impl std::fmt::Display for Leave {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for Leave {}

struct State {
    kernel: Rc<RefCell<Kernel>>,
    pid: i32,
    args: Vec<Vec<u8>>,
    env: Vec<Vec<u8>>,
    action: Option<Action>,
    /// The result a suspended import returns once its stack is rewound.
    resume: Option<i32>,
    stack: i32,
    limits: StoreLimits,
    root: bool,
    /// Fuel left when a command counts as too slow.
    reserve: u64,
    /// The login shell was told to abandon the current line.
    interrupted: bool,
}
type Ctx<'a> = Caller<'a, State>;

fn memory(c: &mut Ctx) -> Memory {
    c.get_export("memory")
        .and_then(Extern::into_memory)
        .expect("checked at start")
}
fn bytes(c: &mut Ctx, at: i32, len: i32) -> Result<Vec<u8>> {
    let m = memory(c);
    let (at, len) = (at as u32 as usize, len as u32 as usize);
    Ok(m.data(&*c)
        .get(at..at.saturating_add(len))
        .ok_or_else(|| format_err!("bad pointer"))?
        .to_vec())
}
fn put(c: &mut Ctx, at: i32, data: &[u8]) -> Result<()> {
    Ok(memory(c).write(c, at as u32 as usize, data)?)
}
fn cstr(c: &mut Ctx, at: i32) -> Result<Vec<u8>> {
    let m = memory(c);
    let rest = m.data(&*c).get(at as u32 as usize..).unwrap_or(&[]);
    let end = rest
        .iter()
        .take(64 * 1024)
        .position(|&b| b == 0)
        .ok_or_else(|| format_err!("bad string"))?;
    Ok(rest[..end].to_vec())
}
fn path(c: &mut Ctx, at: i32) -> Result<String> {
    Ok(String::from_utf8_lossy(&cstr(c, at)?).into_owned())
}
fn strings(c: &mut Ctx, mut at: i32) -> Result<Vec<Vec<u8>>> {
    let mut out = Vec::new();
    loop {
        let p = i32::from_le_bytes(bytes(c, at, 4)?.try_into().unwrap());
        if p == 0 {
            return Ok(out);
        }
        ensure!(out.len() < 1024, "too many arguments");
        out.push(cstr(c, p)?);
        at += 4;
    }
}
fn call(c: &mut Ctx, name: &str, arg: Option<i32>) -> Result<()> {
    let f = c
        .get_export(name)
        .and_then(Extern::into_func)
        .ok_or_else(|| format_err!("no {name}"))?;
    match arg {
        Some(a) => f.typed::<i32, ()>(&*c)?.call(c, a),
        None => f.typed::<(), ()>(&*c)?.call(c, ()),
    }
}
/// Every waiting call and every command of a loop passes here: end what has run too long.
fn check_time(c: &mut Ctx) -> Result<()> {
    let (reserve, root) = (c.data().reserve, c.data().root);
    if c.data().interrupted || c.get_fuel()? > reserve {
        return Ok(());
    }
    {
        let mut k = c.data().kernel.borrow_mut();
        k.late = true;
        if !std::mem::replace(&mut k.noted, true) {
            k.print("\n[stopped: took too long]\n");
        }
    }
    if !root {
        bail!(Leave::Exit(2));
    }
    c.data_mut().interrupted = true;
    // dash checks this flag wherever it is safe to abandon a command.
    let flag = c.get_export("intpending").and_then(Extern::into_global);
    let at = flag
        .ok_or_else(|| format_err!("no intpending"))?
        .get(&mut *c);
    put(c, at.unwrap_i32(), &1i32.to_le_bytes())
}
/// First call: unwind to the host with `action`. Second call, while rewinding: its result.
fn suspend(c: &mut Ctx, action: Action) -> Result<i32> {
    if let Some(value) = c.data_mut().resume.take() {
        call(c, "asyncify_stop_rewind", None)?;
        return Ok(value);
    }
    check_time(c)?;
    c.data_mut().action = Some(action);
    let stack = c.data().stack;
    call(c, "asyncify_start_unwind", Some(stack))?;
    Ok(0)
}
/// Finish a transfer that may have to wait: at once if possible, else by suspending.
fn blocking(c: &mut Ctx, action: Action) -> Result<i32> {
    if c.data().resume.is_none() {
        check_time(c)?;
        let (kernel, pid) = (c.data().kernel.clone(), c.data().pid);
        let m = memory(c);
        if let Some(reply) = poll(&kernel, pid, &action, m.data_mut(&mut *c))? {
            return Ok(reply);
        }
    }
    suspend(c, action)
}
/// Try a waiting call against the kernel.
fn poll(kernel: &RefCell<Kernel>, pid: i32, action: &Action, mem: &mut [u8]) -> Result<Reply> {
    let mut k = kernel.borrow_mut();
    let bad = || format_err!("bad pointer");
    let span = |at: i32, len: i32| {
        (at as u32 as usize)..(at as u32 as usize).saturating_add(len as u32 as usize)
    };
    Ok(match *action {
        Action::Read(fd, at, len) => {
            let mut out = Vec::new();
            let target = mem.get_mut(span(at, len)).ok_or_else(bad)?;
            let reply = k.read(pid, fd, target.len(), &mut out);
            target[..out.len()].copy_from_slice(&out);
            reply
        }
        Action::Write(fd, at, len) => {
            let reply = k.write(pid, fd, mem.get(span(at, len)).ok_or_else(bad)?);
            if reply == Some(-64) {
                bail!(Leave::Exit(13)); // SIGPIPE
            }
            reply
        }
        Action::Wait(status) => match k.wait(pid) {
            Some(Ok((child, code))) => {
                if status != 0 {
                    mem.get_mut(span(status, 4))
                        .ok_or_else(bad)?
                        .copy_from_slice(&code.to_le_bytes());
                }
                Some(child)
            }
            Some(Err(e)) => Some(-e),
            None => None,
        },
        Action::Suspend => {
            let done = k
                .table
                .values()
                .any(|e| e.parent == pid && e.status.is_some());
            let none = !k.table.values().any(|e| e.parent == pid);
            (done || none).then_some(0)
        }
        _ => unreachable!("handled by the scheduler"),
    })
}

fn linker(engine: &Engine) -> Result<Linker<State>> {
    let mut l = Linker::new(engine);
    l.func_wrap("ash", "setjmp", |mut c: Ctx, buf: i32| {
        suspend(&mut c, Action::Setjmp(buf))
    })?;
    l.func_wrap("ash", "longjmp", |mut c: Ctx, buf: i32, v: i32| {
        suspend(&mut c, Action::Longjmp(buf, v)).map(drop)
    })?;
    l.func_wrap("ash", "fork", |mut c: Ctx| suspend(&mut c, Action::Fork))?;
    l.func_wrap("ash", "suspend", |mut c: Ctx| {
        blocking(&mut c, Action::Suspend)
    })?;
    l.func_wrap("ash", "read", |mut c: Ctx, fd: i32, p: i32, n: i32| {
        blocking(&mut c, Action::Read(fd, p, n))
    })?;
    l.func_wrap("ash", "write", |mut c: Ctx, fd: i32, p: i32, n: i32| {
        blocking(&mut c, Action::Write(fd, p, n))
    })?;
    l.func_wrap("ash", "wait", |mut c: Ctx, status: i32, flags: i32| {
        if flags & 1 == 0 {
            return blocking(&mut c, Action::Wait(status));
        }
        let (kernel, pid) = (c.data().kernel.clone(), c.data().pid);
        let m = memory(&mut c);
        Ok(poll(&kernel, pid, &Action::Wait(status), m.data_mut(&mut c))?.unwrap_or(0))
    })?;
    l.func_wrap("ash", "open", |mut c: Ctx, p: i32, flags: i32| {
        let path = path(&mut c, p)?;
        let s = c.data();
        Ok(s.kernel.borrow_mut().open(s.pid, &path, flags))
    })?;
    l.func_wrap("ash", "close", |c: Ctx, fd: i32| {
        let s = c.data();
        let gone = s
            .kernel
            .borrow_mut()
            .table
            .get_mut(&s.pid)
            .unwrap()
            .fds
            .remove(&fd);
        if gone.is_some() { 0 } else { -EBADF }
    })?;
    l.func_wrap("ash", "dup", |c: Ctx, fd: i32, arg: i32, mode: i32| {
        let s = c.data();
        let mut k = s.kernel.borrow_mut();
        let Some(desc) = k.desc(s.pid, fd) else {
            return -EBADF;
        };
        match mode {
            0 | 2 => k.install(s.pid, desc, arg, mode == 2),
            1 if !(0..1024).contains(&arg) => -EBADF,
            _ => {
                let cloexec = mode == 3;
                k.table
                    .get_mut(&s.pid)
                    .unwrap()
                    .fds
                    .insert(arg, Fd { desc, cloexec });
                arg
            }
        }
    })?;
    l.func_wrap("ash", "pipe", |mut c: Ctx, p: i32| {
        let ends = {
            let s = c.data();
            s.kernel.borrow_mut().pipe(s.pid)
        };
        if let Some(&e) = ends.iter().find(|e| **e < 0) {
            return Ok(e);
        }
        put(&mut c, p, &ends.map(i32::to_le_bytes).concat())?;
        Ok(0)
    })?;
    l.func_wrap("ash", "stat", |mut c: Ctx, p: i32, fd: i32, out: i32| {
        let path = path(&mut c, p)?;
        let found = {
            let s = c.data();
            let k = s.kernel.borrow();
            match (fd >= 0).then(|| k.desc(s.pid, fd)) {
                None => k.stat(&path),
                Some(None) => Err(EBADF),
                Some(Some(desc)) => match &*desc {
                    Desc::File(open) => k.stat(&open.borrow().path),
                    Desc::Terminal | Desc::Null => Ok((0o020666, 0)),
                    _ => Ok((0o010666, 0)),
                },
            }
        };
        Ok(match found {
            Ok((mode, size)) => {
                put(
                    &mut c,
                    out,
                    &[mode.to_le_bytes(), size.to_le_bytes()].concat(),
                )?;
                0
            }
            Err(e) => -e,
        })
    })?;
    l.func_wrap(
        "ash",
        "readdir",
        |mut c: Ctx, p: i32, index: i32, out: i32, max: i32| {
            let path = path(&mut c, p)?;
            let name = {
                let k = c.data().kernel.borrow();
                tools::list(&k.fs, &path)
                    .into_iter()
                    .flatten()
                    .nth(index as u32 as usize)
            };
            let Some(name) = name.filter(|n| n.len() < max as usize) else {
                return Ok(0);
            };
            put(&mut c, out, &[name.as_bytes(), b"\0"].concat())?;
            Ok(1)
        },
    )?;
    l.func_wrap(
        "ash",
        "execve",
        |mut c: Ctx, p: i32, argv: i32, env: i32, cwd: i32| {
            let (path, cwd) = (path(&mut c, p)?, path(&mut c, cwd)?);
            let (argv, env) = (strings(&mut c, argv)?, strings(&mut c, env)?);
            let found = c.data().kernel.borrow().stat(&path);
            match found {
                Err(e) => Ok(-e),
                Ok((mode, _)) if mode & 0o100000 == 0 => Ok(-EACCES),
                // A script: dash then runs it with /bin/sh.
                Ok(_) if !path.starts_with("/bin/") => Ok(-ENOEXEC),
                Ok(_) => {
                    let mut argv = argv;
                    let name = path["/bin/".len()..].as_bytes().to_vec();
                    if argv.is_empty() {
                        argv.push(name)
                    } else {
                        argv[0] = name
                    }
                    Err(Leave::Exec(argv, env, cwd).into())
                }
            }
        },
    )?;
    l.func_wrap("ash", "exit", |code: i32| -> Result<()> {
        Err(Leave::Exit((code & 255) << 8).into())
    })?;
    l.func_wrap("ash", "getpid", |c: Ctx| c.data().pid)?;
    l.func_wrap("ash", "clock", |c: Ctx| c.data().kernel.borrow().clock)?;
    const WASI: &str = "wasi_snapshot_preview1";
    l.func_wrap(WASI, "proc_exit", |code: i32| -> Result<()> {
        Err(Leave::Exit((code & 255) << 8).into())
    })?;
    for (name, sizes, env) in [
        ("args_get", "args_sizes_get", false),
        ("environ_get", "environ_sizes_get", true),
    ] {
        let list = move |s: &State| if env { s.env.clone() } else { s.args.clone() };
        l.func_wrap(WASI, sizes, move |mut c: Ctx, count: i32, size: i32| {
            let v = list(c.data());
            put(&mut c, count, &(v.len() as i32).to_le_bytes())?;
            put(
                &mut c,
                size,
                &(v.iter().map(|a| a.len() as i32 + 1).sum::<i32>()).to_le_bytes(),
            )?;
            Ok(0)
        })?;
        l.func_wrap(
            WASI,
            name,
            move |mut c: Ctx, mut ptrs: i32, mut buf: i32| {
                for a in list(c.data()) {
                    put(&mut c, ptrs, &buf.to_le_bytes())?;
                    put(&mut c, buf, &[&a[..], b"\0"].concat())?;
                    ptrs += 4;
                    buf += a.len() as i32 + 1;
                }
                Ok(0)
            },
        )?;
    }
    Ok(l)
}

/// An unwound call stack: its bytes and the C stack pointer.
#[derive(Clone)]
struct Saved {
    frames: Vec<u8>,
    sp: i32,
}
struct Wasm {
    store: Store<State>,
    instance: Instance,
    jumps: HashMap<i32, Saved>,
    waiting: Option<Action>,
    /// Deliver an interrupt to the waiting call.
    signal: bool,
}
enum Body {
    Wasm(Box<Wasm>),
    Tool(tools::Tool),
}

impl Wasm {
    fn new(shell: &Shell, pid: i32, args: Vec<Vec<u8>>, env: Vec<Vec<u8>>) -> Result<Self> {
        let limits = shell.kernel.borrow().limits;
        let state = State {
            kernel: shell.kernel.clone(),
            pid,
            args,
            env,
            action: None,
            resume: None,
            stack: 0,
            limits: StoreLimitsBuilder::new().memory_size(limits.memory).build(),
            root: pid == shell.root,
            reserve: limits.fuel / 4,
            interrupted: false,
        };
        let mut store = Store::new(&shell.engine, state);
        store.limiter(|s| &mut s.limits);
        store.set_fuel(1_000_000)?;
        let instance = shell.pre.instantiate(&mut store)?;
        Ok(Self {
            store,
            instance,
            jumps: HashMap::new(),
            waiting: None,
            signal: false,
        })
    }
    fn call(&mut self, name: &str, arg: i32) -> Result<()> {
        self.instance
            .get_typed_func::<i32, ()>(&mut self.store, name)?
            .call(&mut self.store, arg)
    }
    fn memory(&mut self) -> Memory {
        self.instance
            .get_memory(&mut self.store, "memory")
            .expect("exported")
    }
    fn sp(&mut self) -> Global {
        self.instance
            .get_global(&mut self.store, "__stack_pointer")
            .expect("exported")
    }
    fn int(&mut self, at: i32) -> i32 {
        let m = self.memory();
        i32::from_le_bytes(m.data(&self.store)[at as usize..][..4].try_into().unwrap())
    }
    fn begin(&mut self) -> Result<()> {
        let malloc = self
            .instance
            .get_typed_func::<i32, i32>(&mut self.store, "malloc")?;
        let stack = malloc.call(&mut self.store, STACK_BYTES + 8)?;
        ensure!(stack != 0, "out of memory");
        self.store.data_mut().stack = stack;
        self.reset_stack()
    }
    fn reset_stack(&mut self) -> Result<()> {
        let at = self.store.data().stack;
        let header = [(at + 8).to_le_bytes(), (at + 8 + STACK_BYTES).to_le_bytes()].concat();
        let m = self.memory();
        Ok(m.write(&mut self.store, at as usize, &header)?)
    }
    fn save(&mut self) -> Saved {
        let at = self.store.data().stack;
        let end = self.int(at) as usize;
        let (m, sp) = (self.memory(), self.sp());
        Saved {
            frames: m.data(&self.store)[at as usize + 8..end].to_vec(),
            sp: sp.get(&mut self.store).unwrap_i32(),
        }
    }
    fn restore(&mut self, saved: &Saved) -> Result<()> {
        let at = self.store.data().stack;
        let (m, sp) = (self.memory(), self.sp());
        m.write(&mut self.store, at as usize + 8, &saved.frames)?;
        m.write(
            &mut self.store,
            at as usize,
            &(at + 8 + saved.frames.len() as i32).to_le_bytes(),
        )?;
        sp.set(&mut self.store, Val::I32(saved.sp))
    }
    /// Continue the suspended import with `value`.
    fn rewind(&mut self, value: i32) -> Result<()> {
        self.store.data_mut().resume = Some(value);
        let at = self.store.data().stack;
        self.call("asyncify_start_rewind", at)
    }
    /// A copy of this process, suspended at the same place.
    fn fork(&mut self, shell: &Shell, pid: i32) -> Result<Self> {
        let s = self.store.data();
        let (args, env, stack) = (s.args.clone(), s.env.clone(), s.stack);
        let mut child = Self::new(shell, pid, args, env)?;
        child.store.data_mut().stack = stack;
        let (from, to) = (self.memory(), child.memory());
        let missing = from.size(&self.store) - to.size(&child.store);
        to.grow(&mut child.store, missing)?;
        to.data_mut(&mut child.store)
            .copy_from_slice(from.data(&self.store));
        let sp = self.sp().get(&mut self.store);
        child.sp().set(&mut child.store, sp)?;
        child.jumps = self.jumps.clone();
        Ok(child)
    }
}

pub struct Shell {
    engine: Engine,
    pre: InstancePre<State>,
    kernel: Rc<RefCell<Kernel>>,
    procs: BTreeMap<i32, Body>,
    next_pid: i32,
    root: i32,
}

/// The compiled shell, shared by every computer.
pub struct Program {
    engine: Engine,
    pre: InstancePre<State>,
}
impl Program {
    pub fn new(wasm: &[u8]) -> Result<Self> {
        let mut config = Config::new();
        config.consume_fuel(true);
        let engine = Engine::new(&config)?;
        let module = Module::new(&engine, wasm)?;
        let pre = linker(&engine)?.instantiate_pre(&module)?;
        Ok(Self { engine, pre })
    }
}

impl Shell {
    pub fn new(program: &Program, fs: Filesystem, limits: Limits) -> Result<Self> {
        let kernel = Kernel {
            fs,
            input: VecDeque::new(),
            eof: false,
            output: Vec::new(),
            limits,
            table: BTreeMap::new(),
            clock: 0,
            late: false,
            noted: false,
        };
        let mut shell = Self {
            engine: program.engine.clone(),
            pre: program.pre.clone(),
            kernel: Rc::new(RefCell::new(kernel)),
            procs: BTreeMap::new(),
            next_pid: 1,
            root: 0,
        };
        shell.boot()?;
        Ok(shell)
    }
    fn boot(&mut self) -> Result<()> {
        let pid = self.pid();
        self.root = pid;
        let terminal = Fd {
            desc: Rc::new(Desc::Terminal),
            cloexec: false,
        };
        let fds = (0..3).map(|fd| (fd, terminal.clone())).collect();
        self.kernel.borrow_mut().table.insert(
            pid,
            Entry {
                parent: -1,
                fds,
                status: None,
            },
        );
        let env = ["PATH=/bin", "HOME=/", "PS1=$ ", "PS2=> "]
            .map(|v| v.as_bytes().to_vec())
            .to_vec();
        self.spawn(pid, vec![b"sh".to_vec(), b"-i".to_vec()], env, "/")
    }
    fn pid(&mut self) -> i32 {
        self.next_pid += 1;
        self.next_pid
    }
    fn spawn(&mut self, pid: i32, argv: Vec<Vec<u8>>, env: Vec<Vec<u8>>, cwd: &str) -> Result<()> {
        let body = if argv[0] == b"sh" {
            let mut wasm = Wasm::new(self, pid, argv, env)?;
            wasm.begin()?;
            Body::Wasm(Box::new(wasm))
        } else {
            Body::Tool(tools::Tool::new(argv, cwd))
        };
        self.procs.insert(pid, body);
        Ok(())
    }
    pub fn filesystem(&self) -> Filesystem {
        self.kernel.borrow().fs.clone()
    }
    /// Type `line` and run until the shell waits for more input. Returns the terminal's output.
    pub fn run(&mut self, line: &str) -> String {
        self.kernel
            .borrow_mut()
            .input
            .extend(line.bytes().chain([b'\n']));
        self.settle()
    }
    /// Run until everything waits. Also starts a new shell up to its first prompt.
    pub fn settle(&mut self) -> String {
        let mut fuel = self.kernel.borrow().limits.fuel;
        let mut restarted = false;
        self.kernel.borrow_mut().noted = false;
        if let Some(Body::Wasm(p)) = self.procs.get_mut(&self.root) {
            p.store.data_mut().interrupted = false;
        }
        loop {
            let mut progress = false;
            for pid in self.procs.keys().copied().collect::<Vec<_>>() {
                if let Some(body) = self.procs.remove(&pid) {
                    progress |= self.step(pid, body, &mut fuel);
                }
            }
            if std::mem::take(&mut self.kernel.borrow_mut().late) {
                self.kernel.borrow_mut().input.clear();
                self.kill_children();
                progress = true;
            }
            let why = if fuel == 0 {
                "[shell restarted: the command did not stop]"
            } else if !self.procs.contains_key(&self.root) {
                "[shell restarted]"
            } else if progress {
                continue;
            } else {
                break;
            };
            // Once per command: a shell that cannot start must not be tried forever.
            if std::mem::replace(&mut restarted, true) {
                self.procs.clear();
                self.kernel.borrow_mut().print("\n[computer halted]\n");
                break;
            }
            self.restart(why);
            fuel = self.kernel.borrow().limits.fuel;
        }
        let out = std::mem::take(&mut self.kernel.borrow_mut().output);
        String::from_utf8_lossy(&out).into_owned()
    }
    fn kill_children(&mut self) {
        let root = self.root;
        self.procs.retain(|&pid, _| pid == root);
        let mut k = self.kernel.borrow_mut();
        let children: Vec<_> = k.table.keys().copied().filter(|&p| p != root).collect();
        for pid in children {
            if k.table.get(&pid).is_some_and(|e| e.status.is_none()) {
                k.exit(pid, 2);
            }
        }
    }
    /// Abandon the current command or half-typed input. Variables and files stay.
    pub fn ctrl_c(&mut self) -> String {
        self.kill_children();
        self.kernel.borrow_mut().input.clear();
        if let Some(Body::Wasm(p)) = self.procs.get_mut(&self.root)
            && p.waiting.is_some()
        {
            p.signal = true;
        }
        self.settle()
    }
    fn restart(&mut self, why: &str) {
        self.procs.clear();
        {
            let mut k = self.kernel.borrow_mut();
            k.table.clear();
            k.input.clear();
            k.late = false;
            k.print(&format!("\n{why}\n"));
        }
        if let Err(e) = self.boot() {
            self.kernel.borrow_mut().print(&format!("[{e}]\n"));
        }
    }
    /// Live processes and the memory they hold, in bytes.
    pub fn usage(&mut self) -> (usize, usize) {
        let sizes = self.procs.values_mut().map(|b| match b {
            Body::Wasm(p) => {
                let m = p.memory();
                m.data_size(&p.store)
            }
            Body::Tool(_) => 0,
        });
        (sizes.len(), sizes.sum())
    }
    /// Run one process until it waits. True if anything happened.
    fn step(&mut self, pid: i32, body: Body, fuel: &mut u64) -> bool {
        match body {
            Body::Tool(mut tool) => {
                let (moved, done) = tool.step(&mut self.kernel.borrow_mut(), pid);
                *fuel = fuel.saturating_sub(2000);
                match done {
                    Some(status) => self.kernel.borrow_mut().exit(pid, status),
                    None => {
                        self.procs.insert(pid, Body::Tool(tool));
                    }
                }
                moved || done.is_some()
            }
            Body::Wasm(mut p) => match self.drive(pid, &mut p, fuel) {
                Ok(moved) => {
                    self.procs.insert(pid, Body::Wasm(p));
                    moved
                }
                Err(e) => {
                    drop(p);
                    match e.downcast::<Leave>() {
                        Ok(Leave::Exec(argv, env, cwd)) => {
                            self.kernel
                                .borrow_mut()
                                .table
                                .get_mut(&pid)
                                .unwrap()
                                .fds
                                .retain(|_, f| !f.cloexec);
                            if self.spawn(pid, argv, env, &cwd).is_err() {
                                self.kernel.borrow_mut().exit(pid, 126 << 8);
                            }
                        }
                        Ok(Leave::Exit(status)) => self.kernel.borrow_mut().exit(pid, status),
                        // A trap: out of fuel, bad memory access, stack overflow.
                        Err(_) => self.kernel.borrow_mut().exit(pid, 9),
                    }
                    true
                }
            },
        }
    }
    fn drive(&mut self, pid: i32, p: &mut Wasm, fuel: &mut u64) -> Result<bool> {
        if std::mem::take(&mut p.signal) {
            p.waiting = None;
            p.store.set_fuel(1000)?;
            p.rewind(-EINTR)?;
        }
        if let Some(action) = p.waiting.clone() {
            let m = p.memory();
            match poll(&self.kernel, pid, &action, m.data_mut(&mut p.store))? {
                None => return Ok(false),
                Some(value) => {
                    p.waiting = None;
                    p.store.set_fuel(1000)?;
                    p.rewind(value)?;
                }
            }
        }
        loop {
            p.store.set_fuel(*fuel)?;
            let start = p
                .instance
                .get_typed_func::<(), ()>(&mut p.store, "_start")?;
            let result = start.call(&mut p.store, ());
            *fuel = p.store.get_fuel()?;
            result?;
            p.store.set_fuel(10_000)?;
            let Some(action) = p.store.data_mut().action.take() else {
                bail!(Leave::Exit(0))
            };
            p.instance
                .get_typed_func::<(), ()>(&mut p.store, "asyncify_stop_unwind")?
                .call(&mut p.store, ())?;
            match action {
                Action::Setjmp(buf) => {
                    let saved = p.save();
                    p.jumps.insert(buf, saved);
                    p.rewind(0)?;
                }
                Action::Longjmp(buf, value) => {
                    let saved = p
                        .jumps
                        .get(&buf)
                        .cloned()
                        .ok_or_else(|| format_err!("longjmp without setjmp"))?;
                    p.restore(&saved)?;
                    p.rewind(if value == 0 { 1 } else { value })?;
                }
                Action::Fork => {
                    let child = self.pid();
                    let full = {
                        let k = self.kernel.borrow();
                        k.live() >= k.limits.processes
                    };
                    let copy = if full { None } else { p.fork(self, child).ok() };
                    let Some(mut copy) = copy else {
                        p.rewind(-EAGAIN)?;
                        continue;
                    };
                    let fds = self.kernel.borrow().table[&pid].fds.clone();
                    self.kernel.borrow_mut().table.insert(
                        child,
                        Entry {
                            parent: pid,
                            fds,
                            status: None,
                        },
                    );
                    copy.rewind(0)?;
                    self.procs.insert(child, Body::Wasm(Box::new(copy)));
                    p.rewind(child)?;
                }
                waiting => {
                    p.waiting = Some(waiting);
                    return Ok(true);
                }
            }
        }
    }
}
