//! What the processes of one computer share: files, pipes, the terminal and the process table.
//! Nothing here touches the host.
use crate::programs;
use finality_vfs::{Error as FsError, Filesystem};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

// wasi-libc's errno values.
pub const EACCES: i32 = 2;
pub const EAGAIN: i32 = 6;
pub const EBADF: i32 = 8;
pub const ECHILD: i32 = 12;
pub const EEXIST: i32 = 20;
pub const EFBIG: i32 = 22;
pub const EINTR: i32 = 27;
pub const EINVAL: i32 = 28;
pub const EISDIR: i32 = 31;
pub const EMFILE: i32 = 33;
pub const ENOENT: i32 = 44;
pub const ENOEXEC: i32 = 45;
pub const ENOTDIR: i32 = 54;
pub const ENOTEMPTY: i32 = 55;
pub const EPIPE: i32 = 64;
pub const ESPIPE: i32 = 70;
pub const ESRCH: i32 = 71;

pub const SIGINT: i32 = 2;
pub const SIGCRASH: i32 = 11;
pub const SIGPIPE: i32 = 13;

const PIPE_BYTES: usize = 64 * 1024;
/// A program printing faster than the screen takes it waits.
const TERMINAL_BYTES: usize = 32 * 1024;
const INPUT_BYTES: usize = 16 * 1024;
const MAX_FDS: usize = 64;
const MAX_TABLE: usize = 4096;
const DIR: i32 = 0o040000;

/// Only ever used by one thread at a time; a lock because Wasmtime moves its state.
pub struct Locked<T>(Mutex<T>);
impl<T> Locked<T> {
    pub fn new(value: T) -> Self {
        Self(Mutex::new(value))
    }
    pub fn borrow(&self) -> MutexGuard<'_, T> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub struct Open {
    path: String,
    offset: usize,
    flags: i32,
}
#[derive(Default)]
pub struct Pipe {
    data: VecDeque<u8>,
    reader: Weak<Desc>,
    writer: Weak<Desc>,
}
pub enum Desc {
    Terminal,
    Null,
    /// A file or directory, by path: files have no identity of their own.
    File(Locked<Open>),
    PipeRead(Arc<Locked<Pipe>>),
    PipeWrite(Arc<Locked<Pipe>>),
}
#[derive(Clone)]
pub struct Fd {
    pub desc: Arc<Desc>,
    pub cloexec: bool,
}
pub type Fds = BTreeMap<i32, Fd>;

pub struct Entry {
    pub parent: i32,
    pub fds: Fds,
    /// Set once finished, in the format `waitpid` reports.
    pub status: Option<i32>,
    /// Ctrl+C does not end it: a background job.
    pub ignores_int: bool,
}
/// `None`: the call must wait.
pub type Reply = Option<i32>;

pub struct Kernel {
    pub fs: Filesystem,
    /// Counts changes to `fs`.
    pub changes: u64,
    pub input: VecDeque<u8>,
    /// Ctrl+D: the next read finds the end of its input.
    pub eof: bool,
    pub output: Vec<u8>,
    pub table: BTreeMap<i32, Entry>,
    /// Ctrl+C while the login shell computes.
    pub interrupt: bool,
    /// Processes ended by others, with the signal.
    pub killed: Vec<(i32, i32)>,
    started: Instant,
}

impl Kernel {
    pub fn new(fs: Filesystem) -> Self {
        Self {
            fs,
            changes: 0,
            input: VecDeque::new(),
            eof: false,
            output: Vec::new(),
            table: BTreeMap::new(),
            interrupt: false,
            killed: Vec::new(),
            started: Instant::now(),
        }
    }
    pub fn now(&self) -> i64 {
        i64::try_from(self.started.elapsed().as_millis()).unwrap_or(i64::MAX)
    }
    pub fn realtime() -> i64 {
        let since = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        i64::try_from(since.as_millis()).unwrap_or(0)
    }
    pub fn live(&self) -> usize {
        self.table.values().filter(|e| e.status.is_none()).count()
    }
    fn is_root(&self, pid: i32) -> bool {
        self.table.get(&pid).is_some_and(|e| e.parent == -1)
    }
    /// A message from the computer itself.
    pub fn print(&mut self, text: &str) {
        self.output.extend_from_slice(text.as_bytes());
    }
    /// Text typed at the terminal. False if too much is waiting already.
    pub fn type_text(&mut self, text: &str) -> bool {
        let fits = self.input.len() + text.len() <= INPUT_BYTES;
        if fits {
            self.input.extend(text.bytes());
        }
        fits
    }
    fn changed(&mut self, result: Result<(), FsError>) -> i32 {
        match result {
            Ok(()) => {
                self.changes += 1;
                0
            }
            Err(e) => -errno(e),
        }
    }

    pub fn desc(&self, pid: i32, fd: i32) -> Option<Arc<Desc>> {
        self.table.get(&pid)?.fds.get(&fd).map(|f| f.desc.clone())
    }
    pub fn read(&mut self, pid: i32, fd: i32, max: usize, out: &mut Vec<u8>) -> Reply {
        let Some(desc) = self.desc(pid, fd) else {
            return Some(-EBADF);
        };
        match &*desc {
            Desc::Null => Some(0),
            Desc::PipeWrite(_) => Some(-EBADF),
            Desc::File(open) => {
                let mut open = open.borrow();
                let data = match self.fs.read(&open.path) {
                    Ok(data) => data,
                    Err(e) => return Some(-errno(e)),
                };
                let rest = data.get(open.offset..).unwrap_or(&[]);
                let n = rest.len().min(max);
                out.extend_from_slice(&rest[..n]);
                open.offset += n;
                Some(n as i32)
            }
            Desc::Terminal => {
                // One line at a time, once it is complete.
                let end = self.input.iter().position(|&b| b == b'\n');
                let line = match end {
                    Some(end) => end + 1,
                    // The login shell has nowhere to go; dash would take it for good.
                    None if self.eof && self.input.is_empty() && self.is_root(pid) => {
                        self.eof = false;
                        return None;
                    }
                    None if self.eof => {
                        self.eof = !self.input.is_empty();
                        self.input.len()
                    }
                    None => return None,
                };
                let n = line.min(max);
                out.extend(self.input.drain(..n));
                Some(n as i32)
            }
            Desc::PipeRead(pipe) => {
                let mut pipe = pipe.borrow();
                let n = pipe.data.len().min(max);
                out.extend(pipe.data.drain(..n));
                (n > 0 || max == 0 || pipe.writer.strong_count() == 0).then_some(n as i32)
            }
        }
    }
    pub fn write(&mut self, pid: i32, fd: i32, data: &[u8]) -> Reply {
        let Some(desc) = self.desc(pid, fd) else {
            return Some(-EBADF);
        };
        match &*desc {
            Desc::Null => {}
            Desc::PipeRead(_) => return Some(-EBADF),
            Desc::Terminal => {
                let n = data
                    .len()
                    .min(TERMINAL_BYTES.saturating_sub(self.output.len()));
                if n == 0 && !data.is_empty() {
                    return None;
                }
                self.output.extend_from_slice(&data[..n]);
                return Some(n as i32);
            }
            Desc::File(open) => {
                let mut open = open.borrow();
                if open.flags & 3 == 0 {
                    return Some(-EBADF);
                }
                let mut file = match self.fs.read(&open.path) {
                    Ok(file) => file.to_vec(),
                    Err(e) => return Some(-errno(e)),
                };
                if open.flags & 0x400 != 0 {
                    open.offset = file.len();
                }
                let end = open.offset + data.len();
                if end > finality_vfs::MAX_FILE_BYTES {
                    return Some(-EFBIG);
                }
                file.resize(file.len().max(end), 0);
                file[open.offset..end].copy_from_slice(data);
                let result = self.fs.write(&open.path, &file);
                let result = self.changed(result);
                if result < 0 {
                    return Some(result);
                }
                open.offset = end;
            }
            Desc::PipeWrite(pipe) => {
                let mut pipe = pipe.borrow();
                if pipe.reader.strong_count() == 0 {
                    return Some(-EPIPE);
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
    pub fn stat(&self, path: &str) -> Result<(i32, i32), i32> {
        match path {
            "/dev/null" => return Ok((0o020666, 0)),
            "/dev/tty" => return Ok((0o020620, 0)),
            "/bin" | "/dev" => return Ok((DIR | 0o755, 0)),
            _ => {}
        }
        if let Some(name) = path.strip_prefix("/bin/") {
            return if programs::find(name).is_some() {
                Ok((0o100755, 0))
            } else {
                Err(ENOENT)
            };
        }
        match self.fs.read(path) {
            Ok(data) => Ok((0o100755, data.len() as i32)),
            Err(FsError::IsDirectory) => Ok((DIR | 0o755, 0)),
            Err(e) => Err(errno(e)),
        }
    }
    pub fn stat_fd(&self, pid: i32, fd: i32) -> Result<(i32, i32), i32> {
        match &*self.desc(pid, fd).ok_or(EBADF)? {
            Desc::File(open) => self.stat(&open.borrow().path),
            Desc::Terminal => Ok((0o020620, 0)),
            Desc::Null => Ok((0o020666, 0)),
            _ => Ok((0o010666, 0)),
        }
    }
    pub fn list(&self, path: &str) -> Vec<String> {
        if path == "/bin" {
            return programs::names().map(String::from).collect();
        }
        let mut names = self.fs.list(path).unwrap_or_default();
        if path == "/" {
            names.push("bin".into());
        }
        names
    }
    /// The directory that is to hold `path` must exist, and not be the computer's own.
    fn writable_parent(&self, path: &str) -> Result<(), i32> {
        if path == "/"
            || ["/bin", "/dev"]
                .iter()
                .any(|d| below(path, d) || path == *d)
        {
            return Err(EACCES);
        }
        let parent = &path[..path.rfind('/').unwrap_or(0)];
        match self.stat(if parent.is_empty() { "/" } else { parent })? {
            (mode, _) if mode & DIR != 0 => Ok(()),
            _ => Err(ENOTDIR),
        }
    }
    /// `flags`: 1 write, 2 read and write, 0x40 create, 0x80 only if new, 0x200 empty, 0x400 append.
    pub fn open(&mut self, pid: i32, path: &str, flags: i32) -> i32 {
        let desc = match path {
            "/dev/null" => Desc::Null,
            "/dev/tty" => Desc::Terminal,
            _ => {
                let writes = flags & 3 != 0;
                let empty = match self.stat(path) {
                    Ok(_) if flags & 0xC0 == 0xC0 => return -EEXIST,
                    Ok((mode, _)) if writes && mode & DIR != 0 => return -EISDIR,
                    Ok(_) if writes && below(path, "/bin") => return -EACCES,
                    Ok(_) => writes && flags & 0x200 != 0,
                    Err(ENOENT) if flags & 0x40 != 0 => {
                        if let Err(e) = self.writable_parent(path) {
                            return -e;
                        }
                        true
                    }
                    Err(e) => return -e,
                };
                if empty {
                    let result = self.fs.write(path, b"");
                    let result = self.changed(result);
                    if result < 0 {
                        return result;
                    }
                }
                Desc::File(Locked::new(Open {
                    path: path.into(),
                    offset: 0,
                    flags,
                }))
            }
        };
        self.install(pid, Arc::new(desc), 0, false)
    }
    pub fn install(&mut self, pid: i32, desc: Arc<Desc>, from: i32, cloexec: bool) -> i32 {
        let Some(entry) = self.table.get_mut(&pid) else {
            return -EBADF;
        };
        if entry.fds.len() >= MAX_FDS || !(0..1024).contains(&from) {
            return -EMFILE;
        }
        let free = (from..).find(|fd| !entry.fds.contains_key(fd));
        let fd = free.unwrap_or(from);
        entry.fds.insert(fd, Fd { desc, cloexec });
        fd
    }
    /// `mode`: 0 lowest free from `arg`, 1 exactly `arg`, 2 as 0 and closed by exec, 3 only mark so.
    pub fn dup(&mut self, pid: i32, fd: i32, arg: i32, mode: i32) -> i32 {
        let Some(desc) = self.desc(pid, fd) else {
            return -EBADF;
        };
        match mode {
            0 | 2 => self.install(pid, desc, arg, mode == 2),
            1 if fd == arg => arg,
            _ if !(0..1024).contains(&arg) => -EBADF,
            _ => {
                if let Some(entry) = self.table.get_mut(&pid) {
                    let cloexec = mode == 3;
                    entry.fds.insert(arg, Fd { desc, cloexec });
                }
                arg
            }
        }
    }
    pub fn close(&mut self, pid: i32, fd: i32) -> i32 {
        let gone = self.table.get_mut(&pid).and_then(|e| e.fds.remove(&fd));
        if gone.is_some() { 0 } else { -EBADF }
    }
    pub fn pipe(&mut self, pid: i32) -> [i32; 2] {
        let pipe = Arc::new(Locked::new(Pipe::default()));
        let reader = Arc::new(Desc::PipeRead(pipe.clone()));
        let writer = Arc::new(Desc::PipeWrite(pipe.clone()));
        pipe.borrow().reader = Arc::downgrade(&reader);
        pipe.borrow().writer = Arc::downgrade(&writer);
        [
            self.install(pid, reader, 0, false),
            self.install(pid, writer, 0, false),
        ]
    }
    pub fn seek(&mut self, pid: i32, fd: i32, offset: i32, whence: i32) -> i32 {
        let Some(desc) = self.desc(pid, fd) else {
            return -EBADF;
        };
        let Desc::File(open) = &*desc else {
            return -ESPIPE;
        };
        let mut open = open.borrow();
        let base = match whence {
            0 => 0,
            1 => open.offset as i32,
            _ => self.fs.read(&open.path).map_or(0, <[u8]>::len) as i32,
        };
        match base.checked_add(offset) {
            Some(to @ 0..) => {
                open.offset = to as usize;
                to
            }
            _ => -EINVAL,
        }
    }
    pub fn truncate(&mut self, pid: i32, fd: i32, len: i32) -> i32 {
        let path = match self.path_of(pid, fd) {
            Ok(path) => path,
            Err(e) => return -e,
        };
        let len = len.max(0) as usize;
        if len > finality_vfs::MAX_FILE_BYTES {
            return -EFBIG;
        }
        let mut data = match self.fs.read(&path) {
            Ok(data) => data.to_vec(),
            Err(e) => return -errno(e),
        };
        data.resize(len, 0);
        let result = self.fs.write(&path, &data);
        self.changed(result)
    }
    pub fn path_of(&self, pid: i32, fd: i32) -> Result<String, i32> {
        match &*self.desc(pid, fd).ok_or(EBADF)? {
            Desc::File(open) => Ok(open.borrow().path.clone()),
            _ => Err(ENOTDIR),
        }
    }
    pub fn mkdir(&mut self, path: &str) -> i32 {
        if self.stat(path).is_ok() {
            return -EEXIST;
        }
        if let Err(e) = self.writable_parent(path) {
            return -e;
        }
        let result = self.fs.mkdir(path);
        self.changed(result)
    }
    pub fn unlink(&mut self, path: &str, directory: bool) -> i32 {
        if let Err(e) = self.writable_parent(path) {
            return -e;
        }
        let result = if directory {
            self.fs.rmdir(path)
        } else {
            self.fs.remove(path)
        };
        self.changed(result)
    }
    pub fn rename(&mut self, from: &str, to: &str) -> i32 {
        if let Err(e) = self
            .writable_parent(from)
            .and_then(|()| self.writable_parent(to))
        {
            return -e;
        }
        if from == to {
            return self.stat(from).map_or_else(|e| -e, |_| 0);
        }
        if below(to, from) {
            return -EINVAL;
        }
        let mut next = self.fs.clone();
        let result = rename(&mut next, from, to);
        if result.is_ok() {
            self.fs = next;
        }
        self.changed(result)
    }

    /// Reap a finished child, `which` or any: its pid and status.
    pub fn wait(&mut self, pid: i32, which: i32) -> Option<Result<(i32, i32), i32>> {
        let mut any = false;
        let mine =
            |(child, e): &(&i32, &Entry)| e.parent == pid && (which <= 0 || which == **child);
        let mut done = None;
        for (&child, entry) in self.table.iter().filter(mine) {
            any = true;
            if let Some(status) = entry.status {
                done = Some((child, status));
                break;
            }
        }
        if let Some((child, _)) = done {
            self.table.remove(&child);
        }
        match done {
            Some(done) => Some(Ok(done)),
            None if any => None,
            None => Some(Err(ECHILD)),
        }
    }
    pub fn kill(&mut self, pid: i32, signal: i32) -> i32 {
        // `kill -9 -1`: everything but the login shell. The way out of a runaway background job.
        if pid == -1 {
            let others = self.table.iter().filter(|(_, e)| e.parent != -1);
            let others: Vec<i32> = others.map(|(pid, _)| *pid).collect();
            self.killed
                .extend(others.into_iter().map(|p| (p, signal & 127)));
            return 0;
        }
        if !self.table.get(&pid).is_some_and(|e| e.status.is_none()) {
            return -ESRCH;
        }
        if signal != 0 {
            self.killed.push((pid, signal & 127));
        }
        0
    }
    pub fn exit(&mut self, pid: i32, status: i32) {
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
fn below(path: &str, dir: &str) -> bool {
    path.strip_prefix(dir)
        .is_some_and(|rest| rest.starts_with('/'))
}
fn rename(fs: &mut Filesystem, from: &str, to: &str) -> Result<(), FsError> {
    match fs.read(from) {
        Ok(data) => {
            let data = data.to_vec();
            fs.remove(from)?;
            fs.write(to, &data)
        }
        Err(FsError::IsDirectory) => {
            match fs.rmdir(to) {
                Ok(()) | Err(FsError::NotFound) => {}
                Err(e) => return Err(e),
            }
            fs.mkdir(to)?;
            for name in fs.list(from)? {
                rename(fs, &format!("{from}/{name}"), &format!("{to}/{name}"))?;
            }
            match fs.rmdir(from) {
                // It existed only through its files.
                Err(FsError::NotFound) => Ok(()),
                other => other,
            }
        }
        Err(e) => Err(e),
    }
}
pub fn errno(e: FsError) -> i32 {
    match e {
        FsError::NotFound => ENOENT,
        FsError::IsDirectory => EISDIR,
        FsError::NotDirectory => ENOTDIR,
        FsError::LimitExceeded => EFBIG,
        FsError::Exists => EEXIST,
        FsError::NotEmpty => ENOTEMPTY,
        _ => EINVAL,
    }
}
