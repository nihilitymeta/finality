//! What the processes of one computer share: files, pipes, the terminal and the process table.
//! Nothing here touches the host.
use crate::terminal::Terminal;
use crate::{programs, system};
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
pub const EIO: i32 = 29;
pub const EISDIR: i32 = 31;
pub const EMFILE: i32 = 33;
pub const ENOENT: i32 = 44;
pub const ENOEXEC: i32 = 45;
pub const ENOSPC: i32 = 51;
pub const ENOTDIR: i32 = 54;
pub const ENOTEMPTY: i32 = 55;
pub const EPIPE: i32 = 64;
pub const ESPIPE: i32 = 70;
pub const ESRCH: i32 = 71;

pub const SIGINT: i32 = 2;
pub const SIGCRASH: i32 = 11;
pub const SIGPIPE: i32 = 13;
pub const SIGWINCH: i32 = 28;

const PIPE_BYTES: usize = 64 * 1024;
const MAX_FDS: usize = 64;
const MAX_TABLE: usize = 4096;
/// Bytes of deleted files kept for programs that have them open.
const MAX_GONE: usize = 1 << 20;
const DIR: i32 = 0o040000;

/// Other disks of the world, for `/bin/recover`. The owner decides who may see them, at every
/// call; errors are shown to the player. Called on the computer's thread.
pub trait Disks: Send {
    /// Look again, and count them. `None`: ask again soon.
    fn list(&mut self) -> Result<Option<usize>, String>;
    /// A line about one of them, and whether it seems lost.
    fn describe(&mut self, index: usize) -> Result<(bool, String), String>;
    /// The files of the disk whose name begins with `name`.
    fn load(&mut self, name: &str) -> Result<Filesystem, String>;
}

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

/// A file that programs have open, one for all of them.
struct Node {
    /// Follows the file when it is renamed.
    path: String,
    /// The contents, once the file was deleted or replaced.
    gone: Option<Vec<u8>>,
}
pub struct Open {
    node: Arc<Locked<Node>>,
    offset: usize,
    flags: i32,
}
impl Open {
    fn reads(&self) -> bool {
        self.flags & 3 != 1
    }
    fn writes(&self) -> bool {
        self.flags & 3 != 0
    }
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
    /// A file or directory.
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
    /// What Ctrl+C does.
    pub on_interrupt: Handling,
    /// It wants to know when the window changes its size.
    pub on_resize: bool,
    /// Signals to deliver, one bit each.
    pub pending: u32,
    /// Ctrl+C came while it computed.
    pub interrupt: bool,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Handling {
    /// End the process.
    Default,
    /// A background job.
    Ignore,
    /// Tell the process.
    Handle,
}
/// `None`: the call must wait.
pub type Reply = Option<i32>;

pub struct Kernel {
    pub fs: Filesystem,
    /// Counts changes to `fs`.
    pub changes: u64,
    pub terminal: Terminal,
    /// What programs printed since it was last taken.
    pub output: Vec<u8>,
    pub table: BTreeMap<i32, Entry>,
    nodes: Vec<Weak<Locked<Node>>>,
    /// Processes ended by others, with the signal.
    pub killed: BTreeMap<i32, i32>,
    /// The login shell is still dash, not a program it was replaced with.
    pub login: bool,
    pub disks: Option<Box<dyn Disks>>,
    started: Instant,
}

impl Kernel {
    pub fn new(mut fs: Filesystem) -> Self {
        // Files from before these directories became the computer's own.
        let mut changes = 0;
        for own in ["/usr", "/bin", "/dev"] {
            let names = fs.list("/").unwrap_or_default();
            let taken = |path: &str| names.iter().any(|n| *n == path[1..]);
            let mut to = (0..100).map(|n| format!("{own}.old{n}"));
            let to = to.find(|to| !taken(to));
            if taken(own) && to.is_some_and(|to| fs.rename(own, &to).is_ok()) {
                changes += 1;
            }
        }
        Self {
            fs,
            changes,
            terminal: Terminal::new(),
            output: Vec::new(),
            table: BTreeMap::new(),
            nodes: Vec::new(),
            killed: BTreeMap::new(),
            login: true,
            disks: None,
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
    fn is_login(&self, pid: i32) -> bool {
        self.login && self.table.get(&pid).is_some_and(|e| e.parent == -1)
    }
    /// A message from the computer itself.
    pub fn print(&mut self, text: &str) {
        self.output.extend_from_slice(text.as_bytes());
        self.terminal.print(text.as_bytes());
    }
    /// The next signal to deliver to a process, or 0.
    pub fn take_signal(&mut self, pid: i32) -> i32 {
        let Some(entry) = self.table.get_mut(&pid).filter(|e| e.pending != 0) else {
            return 0;
        };
        let signal = entry.pending.trailing_zeros();
        entry.pending &= !(1 << signal);
        signal as i32
    }
    pub fn signalled(&self, pid: i32) -> bool {
        self.table.get(&pid).is_some_and(|e| e.pending != 0)
    }
    /// A file's contents, the computer's own first.
    fn contents(&self, path: &str) -> Result<&[u8], i32> {
        match system::find(path) {
            Some(system::Found::File(data)) => Ok(data),
            Some(system::Found::Directory) => Err(EISDIR),
            None => self.fs.read(path).map_err(errno),
        }
    }
    fn data<'a>(&'a self, node: &'a Node) -> Result<&'a [u8], i32> {
        match &node.gone {
            Some(data) => Ok(data),
            None => self.contents(&node.path),
        }
    }
    fn store(&mut self, node: &Locked<Node>, data: Vec<u8>) -> i32 {
        if data.len() > finality_vfs::MAX_FILE_BYTES {
            return -EFBIG;
        }
        let gone = node.borrow().gone.as_ref().map(Vec::len);
        if let Some(old) = gone {
            if self.kept() - old + data.len() > MAX_GONE {
                return -ENOSPC;
            }
            node.borrow().gone = Some(data);
            return 0;
        }
        let path = node.borrow().path.clone();
        let result = self.fs.write(&path, &data);
        self.changed(result)
    }
    fn nodes(&self) -> impl Iterator<Item = Arc<Locked<Node>>> {
        self.nodes.iter().filter_map(Weak::upgrade)
    }
    /// The open file at `path`.
    fn node(&self, path: &str) -> Option<Arc<Locked<Node>>> {
        self.nodes().find(|n| {
            let n = n.borrow();
            n.gone.is_none() && n.path == path
        })
    }
    /// Bytes of deleted files that are still open.
    fn kept(&self) -> usize {
        let sizes = self
            .nodes()
            .map(|n| n.borrow().gone.as_ref().map_or(0, Vec::len));
        sizes.sum()
    }
    /// The file at `path` is about to go: programs that have it open keep its contents. Fails,
    /// changing nothing, if that is too much.
    fn detach(&self, path: &str) -> Result<(), i32> {
        if let (Some(node), Ok(data)) = (self.node(path), self.contents(path)) {
            if self.kept() + data.len() > MAX_GONE {
                return Err(ENOSPC);
            }
            node.borrow().gone = Some(data.to_vec());
        }
        Ok(())
    }
    /// The start of a script, to look for `#!`.
    pub fn script(&self, path: &str) -> Result<&[u8], i32> {
        self.contents(path)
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
                if !open.reads() {
                    return Some(-EBADF);
                }
                let n = match self.data(&open.node.borrow()) {
                    Ok(data) => {
                        let rest = data.get(open.offset..).unwrap_or(&[]);
                        let n = rest.len().min(max);
                        out.extend_from_slice(&rest[..n]);
                        n
                    }
                    Err(e) => return Some(-e),
                };
                open.offset += n;
                Some(n as i32)
            }
            Desc::Terminal => {
                let login = self.is_login(pid);
                self.terminal.read(max, login, out).map(|n| n as i32)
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
                let n = self.terminal.write(data);
                if n == 0 && !data.is_empty() {
                    return None;
                }
                self.output.extend_from_slice(&data[..n]);
                return Some(n as i32);
            }
            Desc::File(open) => {
                let mut open = open.borrow();
                if !open.writes() {
                    return Some(-EBADF);
                }
                let mut file = match self.data(&open.node.borrow()) {
                    Ok(file) => file.to_vec(),
                    Err(e) => return Some(-e),
                };
                if open.flags & 0x400 != 0 {
                    open.offset = file.len();
                }
                let end = open.offset.saturating_add(data.len());
                if end > finality_vfs::MAX_FILE_BYTES {
                    return Some(-EFBIG);
                }
                file.resize(file.len().max(end), 0);
                file[open.offset..end].copy_from_slice(data);
                let result = self.store(&open.node, file);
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
    /// Whether a read would not wait.
    pub fn ready(&self, pid: i32, fd: i32) -> Result<bool, i32> {
        Ok(match &*self.desc(pid, fd).ok_or(EBADF)? {
            Desc::Terminal => self.terminal.ready(),
            Desc::PipeRead(pipe) => {
                let pipe = pipe.borrow();
                !pipe.data.is_empty() || pipe.writer.strong_count() == 0
            }
            _ => true,
        })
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
        match self.contents(path) {
            Ok(data) => Ok((0o100755, data.len() as i32)),
            Err(EISDIR) => Ok((DIR | 0o755, 0)),
            Err(e) => Err(e),
        }
    }
    pub fn stat_fd(&self, pid: i32, fd: i32) -> Result<(i32, i32), i32> {
        match &*self.desc(pid, fd).ok_or(EBADF)? {
            Desc::File(open) => {
                let open = open.borrow();
                let node = open.node.borrow();
                match &node.gone {
                    Some(data) => Ok((0o100755, data.len() as i32)),
                    None => self.stat(&node.path),
                }
            }
            Desc::Terminal => Ok((0o020620, 0)),
            Desc::Null => Ok((0o020666, 0)),
            _ => Ok((0o010666, 0)),
        }
    }
    /// How a descriptor was opened: 0 to read, 1 to write, 2 both, and 0x400 to append.
    pub fn flags(&self, pid: i32, fd: i32) -> i32 {
        match self.desc(pid, fd).as_deref() {
            None => -EBADF,
            Some(Desc::File(open)) => open.borrow().flags & 0x403,
            Some(Desc::PipeRead(_)) => 0,
            Some(Desc::PipeWrite(_)) => 1,
            Some(Desc::Terminal | Desc::Null) => 2,
        }
    }
    pub fn list(&self, path: &str) -> Vec<String> {
        if path == "/bin" {
            return programs::names().map(String::from).collect();
        }
        if system::owns(path) {
            return system::list(path);
        }
        let mut names = self.fs.list(path).unwrap_or_default();
        if path == "/" {
            names.retain(|n| n != "usr" && n != "bin" && n != "dev");
            names.extend(["bin".into(), "usr".into()]);
        }
        names
    }
    /// The directory that is to hold `path` must exist, and not be the computer's own.
    fn writable_parent(&self, path: &str) -> Result<(), i32> {
        if path == "/" || is_system(path) {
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
        if flags & 3 == 3 {
            return -EINVAL;
        }
        // Before anything is created or emptied.
        if self.room(pid) == 0 {
            return -EMFILE;
        }
        let desc = match path {
            "/dev/null" => Desc::Null,
            "/dev/tty" => Desc::Terminal,
            _ => {
                let writes = flags & 3 != 0;
                let empty = match self.stat(path) {
                    Ok(_) if flags & 0xC0 == 0xC0 => return -EEXIST,
                    Ok((mode, _)) if writes && mode & DIR != 0 => return -EISDIR,
                    Ok(_) if writes && is_system(path) => return -EACCES,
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
                let node = self.node(path).unwrap_or_else(|| {
                    let path = path.into();
                    let node = Arc::new(Locked::new(Node { path, gone: None }));
                    self.nodes.retain(|n| n.strong_count() > 0);
                    self.nodes.push(Arc::downgrade(&node));
                    node
                });
                Desc::File(Locked::new(Open {
                    node,
                    offset: 0,
                    flags,
                }))
            }
        };
        self.install(pid, Arc::new(desc), 0, false)
    }
    /// Descriptors a process may still open.
    fn room(&self, pid: i32) -> usize {
        let used = self.table.get(&pid).map(|e| e.fds.len());
        used.map_or(0, |n| MAX_FDS.saturating_sub(n))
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
            1 | 3 if (0..1024).contains(&arg) => {
                let room = self.room(pid);
                let Some(entry) = self.table.get_mut(&pid) else {
                    return -EBADF;
                };
                if room == 0 && !entry.fds.contains_key(&arg) {
                    return -EMFILE;
                }
                let cloexec = mode == 3;
                entry.fds.insert(arg, Fd { desc, cloexec });
                arg
            }
            1 | 3 => -EBADF,
            _ => -EINVAL,
        }
    }
    pub fn close(&mut self, pid: i32, fd: i32) -> i32 {
        let gone = self.table.get_mut(&pid).and_then(|e| e.fds.remove(&fd));
        if gone.is_some() { 0 } else { -EBADF }
    }
    pub fn pipe(&mut self, pid: i32) -> Result<[i32; 2], i32> {
        if self.room(pid) < 2 {
            return Err(EMFILE);
        }
        let pipe = Arc::new(Locked::new(Pipe::default()));
        let reader = Arc::new(Desc::PipeRead(pipe.clone()));
        let writer = Arc::new(Desc::PipeWrite(pipe.clone()));
        pipe.borrow().reader = Arc::downgrade(&reader);
        pipe.borrow().writer = Arc::downgrade(&writer);
        Ok([
            self.install(pid, reader, 0, false),
            self.install(pid, writer, 0, false),
        ])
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
            1 => open.offset,
            2 => self.data(&open.node.borrow()).map_or(0, <[u8]>::len),
            _ => return -EINVAL,
        };
        match i32::try_from(base).ok().and_then(|b| b.checked_add(offset)) {
            Some(to @ 0..) => {
                open.offset = to as usize;
                to
            }
            _ => -EINVAL,
        }
    }
    pub fn truncate(&mut self, pid: i32, fd: i32, len: i32) -> i32 {
        let Some(desc) = self.desc(pid, fd) else {
            return -EBADF;
        };
        let (Desc::File(open), Ok(len)) = (&*desc, usize::try_from(len)) else {
            return -EINVAL;
        };
        let open = open.borrow();
        if !open.writes() {
            return -EINVAL;
        }
        if len > finality_vfs::MAX_FILE_BYTES {
            return -EFBIG;
        }
        let mut data = match self.data(&open.node.borrow()) {
            Ok(data) => data.to_vec(),
            Err(e) => return -e,
        };
        data.resize(len, 0);
        self.store(&open.node, data)
    }
    pub fn path_of(&self, pid: i32, fd: i32) -> Result<String, i32> {
        if let Desc::File(open) = &*self.desc(pid, fd).ok_or(EBADF)? {
            let open = open.borrow();
            let node = open.node.borrow();
            if node.gone.is_none() {
                return Ok(node.path.clone());
            }
        }
        Err(ENOTDIR)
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
            if let Err(e) = self.detach(path) {
                return -e;
            }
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
        // Check first: programs lose their hold on a replaced file only if it is replaced.
        let mut next = self.fs.clone();
        let result = next.rename(from, to);
        if result.is_ok() {
            if let Err(e) = self.detach(to) {
                return -e;
            }
            self.fs = next;
            for node in self.nodes() {
                let mut node = node.borrow();
                let rest = node.path.strip_prefix(from);
                let rest = rest.filter(|r| r.is_empty() || r.starts_with('/'));
                if let Some(rest) = rest.filter(|_| node.gone.is_none()) {
                    node.path = format!("{to}{rest}");
                }
            }
        }
        self.changed(result)
    }

    /// Copy the files of another disk into a directory: all of them or none.
    pub fn recover(&mut self, name: &str, dir: &str) -> Result<(), String> {
        let from = self.disks.as_mut().ok_or(NO_DISKS)?.load(name)?;
        let hidden = |n: &String| is_system(&format!("/{n}"));
        if is_system(dir) || dir == "/" && from.list("/").is_ok_and(|n| n.iter().any(hidden)) {
            return Err("the computer's own directories cannot be written".into());
        }
        self.fs.copy_in(&from, dir).map_err(|e| match e {
            FsError::LimitExceeded => {
                "the files do not fit on this disk: use a new computer, and / as the directory"
            }
            FsError::Exists | FsError::IsDirectory | FsError::NotDirectory => {
                "files are in the way: name another directory"
            }
            _ => "no such directory",
        })?;
        self.changes += 1;
        Ok(())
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
        if !(0..32).contains(&signal) {
            return -EINVAL;
        }
        // `kill -9 -1`: everything but the login shell. The way out of a runaway background job.
        let alive = |(p, e): &(&i32, &Entry)| {
            e.status.is_none() && (**p == pid || pid == -1 && e.parent != -1)
        };
        let targets: Vec<i32> = self.table.iter().filter(alive).map(|(p, _)| *p).collect();
        if targets.is_empty() {
            return -ESRCH;
        }
        if signal != 0 {
            for target in targets {
                self.killed.entry(target).or_insert(signal);
            }
        }
        0
    }
    pub fn exit(&mut self, pid: i32, status: i32) {
        for entry in self.table.values_mut().filter(|e| e.parent == pid) {
            entry.parent = 0;
        }
        self.terminal.ended(pid);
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
pub const NO_DISKS: &str = "this computer has no access to other disks";
fn is_system(path: &str) -> bool {
    let own = ["/bin", "/dev"];
    system::owns(path) || own.iter().any(|d| path == *d || below(path, d))
}
fn below(path: &str, dir: &str) -> bool {
    path.strip_prefix(dir)
        .is_some_and(|rest| rest.starts_with('/'))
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

#[cfg(test)]
mod tests {
    use super::*;

    fn kernel(open: usize) -> Kernel {
        let mut fs = Filesystem::new();
        fs.write("/note", b"kept").unwrap();
        let mut k = Kernel::new(fs);
        let entry = Entry {
            parent: -1,
            fds: Fds::new(),
            status: None,
            on_interrupt: Handling::Default,
            on_resize: false,
            pending: 0,
            interrupt: false,
        };
        k.table.insert(1, entry);
        for _ in 0..open {
            assert!(k.open(1, "/note", 0) >= 0);
        }
        k
    }

    #[test]
    fn a_full_descriptor_table_changes_nothing() {
        let mut k = kernel(MAX_FDS);
        assert_eq!(k.open(1, "/note", 0x201), -EMFILE);
        assert_eq!(k.open(1, "/new", 0x41), -EMFILE);
        assert_eq!(k.fs.read("/note"), Ok(&b"kept"[..]));
        assert_eq!(k.dup(1, 0, 100, 1), -EMFILE);
        assert_eq!(k.dup(1, 0, 5, 1), 5);
        let mut k = kernel(MAX_FDS - 1);
        assert_eq!(k.pipe(1), Err(EMFILE));
        assert_eq!(k.table[&1].fds.len(), MAX_FDS - 1);
    }

    #[test]
    fn descriptors_do_only_what_they_were_opened_for() {
        let mut k = kernel(1);
        assert_eq!(k.write(1, 0, b"x"), Some(-EBADF));
        assert_eq!(k.truncate(1, 0, 0), -EINVAL);
        let w = k.open(1, "/note", 1);
        assert_eq!(k.read(1, w, 10, &mut Vec::new()), Some(-EBADF));
        assert_eq!(k.truncate(1, w, -1), -EINVAL);
        assert_eq!(k.truncate(1, w, i32::MAX), -EFBIG);
        assert_eq!((k.flags(1, 0), k.flags(1, w)), (0, 1));
        assert_eq!(k.seek(1, w, 0, 3), -EINVAL);
        assert_eq!(k.seek(1, w, i32::MAX, 0), i32::MAX);
        assert_eq!(k.seek(1, w, i32::MAX, 1), -EINVAL);
        assert_eq!(k.write(1, w, b"x"), Some(-EFBIG));
        assert_eq!(k.dup(1, 0, 3, 9), -EINVAL);
        assert_eq!(k.open(1, "/note", 3), -EINVAL);
        assert_eq!(k.kill(1, 99), -EINVAL);
        assert_eq!(k.fs.read("/note"), Ok(&b"kept"[..]));
    }

    #[test]
    fn open_files_survive_renaming_replacing_and_deleting() {
        let mut k = kernel(0);
        let old = k.open(1, "/note", 2);
        assert_eq!(k.mkdir("/d"), 0);
        assert_eq!(k.rename("/note", "/d/n"), 0);
        assert_eq!(k.rename("/d", "/e"), 0);
        assert_eq!(k.write(1, old, b"K"), Some(1));
        assert_eq!(k.fs.read("/e/n"), Ok(&b"Kept"[..]));
        k.fs.write("/other", b"new").unwrap();
        assert_eq!(k.rename("/other", "/e/n"), 0);
        let mut out = Vec::new();
        assert_eq!(k.write(1, old, b"E"), Some(1));
        k.read(1, old, 10, &mut out);
        assert_eq!((&out[..], k.fs.read("/e/n")), (&b"pt"[..], Ok(&b"new"[..])));
        assert_eq!(k.stat_fd(1, old), Ok((0o100755, 4)));
        let new = k.open(1, "/e/n", 0);
        assert_eq!(k.unlink("/e/n", false), 0);
        out.clear();
        k.read(1, new, 10, &mut out);
        assert_eq!(out, b"new");
        assert_eq!(k.rename("/nope", "/e"), -ENOENT);
        assert_eq!(k.rename("/e", "/usr/x"), -EACCES);
    }

    #[test]
    fn everyone_sees_the_same_deleted_file() {
        let mut k = kernel(1);
        let w = k.open(1, "/note", 0x401);
        assert_eq!(k.unlink("/note", false), 0);
        assert_eq!(k.write(1, w, b" new"), Some(4));
        let mut out = Vec::new();
        k.read(1, 0, 20, &mut out);
        assert_eq!(out, b"kept new");
        // Only so much is kept, and nothing is lost quietly.
        let big = vec![1; finality_vfs::MAX_FILE_BYTES];
        let last = (0..20).find(|_| {
            k.fs.write("/big", &big).unwrap();
            assert!(k.open(1, "/big", 0) > 0);
            k.unlink("/big", false) != 0
        });
        assert_eq!(last, Some(15));
        assert_eq!(k.fs.read("/big"), Ok(&big[..]));
    }

    #[test]
    fn files_in_the_way_of_the_system_are_moved() {
        let mut fs = Filesystem::new();
        fs.mkdir("/usr").unwrap();
        fs.write("/usr/note", b"mine").unwrap();
        let k = Kernel::new(fs);
        assert_eq!(k.fs.read("/usr.old0/note"), Ok(&b"mine"[..]));
        assert_eq!(k.changes, 1);
    }
}
