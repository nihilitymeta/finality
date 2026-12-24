//! In-game computers: a real shell and its programs as sandboxed WebAssembly processes over a
//! virtual disk. See README.md.
use finality_vfs::Filesystem;
use kernel::{Desc, EAGAIN, Entry, Fd, Handling, Kernel, Locked, SIGINT, SIGWINCH};
use process::{Exec, Host, Leave, Process, Progress, State, Wasm};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use wasmtime::Linker;

mod kernel;
mod process;
mod programs;
mod system;
mod terminal;
mod worker;
pub use kernel::Disks;
pub use programs::available;
use terminal::Signal;
pub use terminal::{Input, Screen, Span};
pub use worker::{Computers, Event, Save};

const PROCESSES: usize = 24;
/// Steps the login shell may ignore Ctrl+C for before it is replaced.
const PATIENCE: u32 = 3000;

/// What a turn achieved.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Turn {
    /// There is more to compute.
    Busy,
    /// Everything waits: for input, or until something wakes up in this many milliseconds.
    Idle(Option<u64>),
}

/// How many bytes at the end are a character's beginning only.
fn unfinished(bytes: &[u8]) -> usize {
    let tail = bytes.iter().rev().take(3);
    let lead = tail.enumerate().find(|(_, b)| **b & 0xC0 != 0x80);
    match lead {
        Some((n, 0xC0..=0xDF)) if n < 1 => n + 1,
        Some((n, 0xE0..=0xEF)) if n < 2 => n + 1,
        Some((n, 0xF0..=0xF7)) => n + 1,
        _ => 0,
    }
}

/// One computer: a login shell and whatever it started. Belongs to one thread.
pub struct Computer {
    host: Host,
    processes: BTreeMap<i32, Process>,
    last_new: i32,
    /// Who had the last slice.
    last: i32,
    root: i32,
    /// Counts steps since an unanswered Ctrl+C.
    ignoring: Option<u32>,
    /// The shell could not start; tried again when someone types.
    halted: bool,
}

/// The calls programs may make, prepared once per thread.
pub fn prepare() -> Result<Arc<Linker<State>>, String> {
    let linker = process::linker(programs::engine()?).map_err(|e| e.to_string())?;
    Ok(Arc::new(linker))
}

impl Computer {
    pub fn new(linker: &Arc<Linker<State>>, disk: Filesystem) -> Result<Self, String> {
        let mut computer = Self {
            host: Host {
                kernel: Arc::new(Locked::new(Kernel::new(disk))),
                linker: linker.clone(),
                memory_used: Arc::new(AtomicUsize::new(0)),
            },
            processes: BTreeMap::new(),
            last_new: 1,
            last: 1,
            root: 0,
            ignoring: None,
            halted: false,
        };
        computer.boot()?;
        Ok(computer)
    }
    /// Let `/bin/recover` see other disks.
    pub fn connect(&mut self, disks: Box<dyn Disks>) {
        self.host.kernel.borrow().disks = Some(disks);
    }
    /// The next number after the last used, round and round.
    fn free_pid(&mut self) -> i32 {
        let k = self.host.kernel.borrow();
        let mut pid = self.last_new;
        loop {
            pid = if pid >= 30_000 { 2 } else { pid + 1 };
            if !k.table.contains_key(&pid) {
                break;
            }
        }
        drop(k);
        self.last_new = pid;
        pid
    }
    fn boot(&mut self) -> Result<(), String> {
        self.root = self.free_pid();
        self.host.kernel.borrow().login = true;
        let terminal = Fd {
            desc: Arc::new(Desc::Terminal),
            cloexec: false,
        };
        let entry = Entry {
            parent: -1,
            fds: (0..3).map(|fd| (fd, terminal.clone())).collect(),
            status: None,
            on_interrupt: Handling::Default,
            on_resize: false,
            pending: 0,
            interrupt: false,
        };
        self.host.kernel.borrow().table.insert(self.root, entry);
        let env = [
            "PATH=/bin",
            "HOME=/",
            "USER=user",
            "PS1=$ ",
            "PS2=> ",
            "TERM=xterm-256color",
            "EDITOR=vim",
        ];
        let exec = Exec {
            args: ["sh", "-i"].map(|a| a.as_bytes().to_vec()).to_vec(),
            env: env.map(|v| v.as_bytes().to_vec()).to_vec(),
        };
        let shell = Wasm::start(&self.host, self.root, exec).map_err(|e| format!("{e:#}"))?;
        self.processes.insert(self.root, Process::Ready(shell));
        Ok(())
    }

    /// What a player does at the keyboard.
    pub fn input(&mut self, input: Input) {
        self.halted = false;
        let signal = self.host.kernel.borrow().terminal.handle(input);
        if let Some(signal) = signal {
            self.interrupt(signal == Signal::Kill);
        }
    }
    /// Text a program reads as if typed, without the line editor. False if too much is waiting.
    pub fn feed(&mut self, text: &str) -> bool {
        self.halted = false;
        self.host.kernel.borrow().terminal.feed(text)
    }
    pub fn resize(&mut self, rows: u16, cols: u16) {
        let mut k = self.host.kernel.borrow();
        if k.terminal.resize(rows, cols) {
            for entry in k.table.values_mut().filter(|e| e.on_resize) {
                entry.pending |= 1 << SIGWINCH;
            }
        }
    }
    /// Look further back at what scrolled away, or forward if negative.
    pub fn scroll(&mut self, by: i32) {
        self.host.kernel.borrow().terminal.scroll(by);
    }
    /// A message from the computer itself.
    pub fn print(&self, text: &str) {
        self.host.kernel.borrow().print(text);
    }
    /// The visible screen, and a number that changes whenever it does.
    pub fn screen(&self) -> (Screen, u64) {
        let k = self.host.kernel.borrow();
        (k.terminal.screen(), k.terminal.changes)
    }
    pub fn screen_changes(&self) -> u64 {
        self.host.kernel.borrow().terminal.changes
    }
    /// Ctrl+C: end the current command, or tell it if it wants to know, and drop half-typed
    /// input. Variables, files and background jobs stay. `force` ends the command in any case.
    pub fn interrupt(&mut self, force: bool) {
        let mut k = self.host.kernel.borrow();
        k.terminal.flush_input();
        let login = k.login;
        let mut ended = Vec::new();
        for (&pid, entry) in k.table.iter_mut().filter(|(_, e)| e.status.is_none()) {
            let root = pid == self.root && login;
            match entry.on_interrupt {
                Handling::Ignore => {}
                Handling::Default if !root => ended.push(pid),
                Handling::Handle if force && !root => ended.push(pid),
                _ => {
                    entry.pending |= 1 << SIGINT;
                    let process = self.processes.get(&pid);
                    entry.interrupt = !process.is_some_and(Process::waits);
                }
            }
        }
        for pid in ended {
            self.processes.remove(&pid);
            k.exit(pid, SIGINT);
        }
        self.ignoring = Some(0);
    }
    /// Take what was printed since the last call. Programs that waited to print go on.
    pub fn output(&mut self) -> String {
        let mut k = self.host.kernel.borrow();
        k.terminal.seen();
        let mut bytes = std::mem::take(&mut k.output);
        // The rest of a character may follow.
        k.output = bytes.split_off(bytes.len() - unfinished(&bytes));
        String::from_utf8_lossy(&bytes).into_owned()
    }
    /// The disk, and a number that changes whenever it does.
    pub fn disk(&self) -> (Filesystem, u64) {
        let k = self.host.kernel.borrow();
        (k.fs.clone(), k.changes)
    }
    pub fn changes(&self) -> u64 {
        self.host.kernel.borrow().changes
    }
    /// Only the login shell is left, waiting for a command. Its `read` asks for single bytes.
    pub fn at_rest(&self) -> bool {
        let k = self.host.kernel.borrow();
        let prompt = |p: &Process| match p {
            Process::Ready(p) => matches!(p.waiting, Some(process::Action::Read(_, _, 2..))),
            _ => false,
        };
        k.login
            && self.processes.len() == 1
            && self.processes.values().all(prompt)
            && !k.terminal.ready()
            && !k.terminal.typing()
    }
    /// Live processes and the memory they hold, in bytes.
    pub fn usage(&self) -> (usize, usize) {
        (
            self.processes.len(),
            self.host.memory_used.load(Ordering::Relaxed),
        )
    }

    /// Give the processes slices in turn until `limit` has passed or all wait.
    pub fn run(&mut self, limit: Duration) -> Turn {
        let start = Instant::now();
        if self.halted || !self.processes.contains_key(&self.root) && !self.restart() {
            return Turn::Idle(None);
        }
        // Processes in a row that had nothing to do.
        let mut waiting = 0;
        while waiting < self.processes.len() {
            if self.host.kernel.borrow().terminal.type_on() {
                waiting = 0;
            }
            // The next one after the last, and round again.
            let next = self.processes.range(self.last + 1..).next();
            let next = next.or_else(|| self.processes.iter().next());
            let Some((&pid, _)) = next else { break };
            self.last = pid;
            if let Some(process) = self.processes.remove(&pid) {
                waiting = if self.step(pid, process) {
                    0
                } else {
                    waiting + 1
                };
            }
            self.bury();
            if !self.processes.contains_key(&self.root) && !self.restart() {
                return Turn::Idle(None);
            }
            if start.elapsed() >= limit {
                return Turn::Busy;
            }
        }
        Turn::Idle(self.wakes_in())
    }
    fn wakes_in(&self) -> Option<u64> {
        let now = self.host.kernel.borrow().now();
        let sleeping = self.processes.values().filter_map(|p| match p {
            Process::Ready(p) => match p.waiting {
                Some(process::Action::Sleep(until) | process::Action::Ready(_, Some(until))) => {
                    Some((until - now).max(0) as u64)
                }
                _ => None,
            },
            Process::Starting(_) => Some(10),
            Process::Computing(_) => None,
        });
        sleeping.min()
    }
    /// End what others killed.
    fn bury(&mut self) {
        let mut k = self.host.kernel.borrow();
        for (pid, signal) in std::mem::take(&mut k.killed) {
            if self.processes.remove(&pid).is_some() {
                k.exit(pid, signal);
            }
        }
        // Answered once the shell waits, for a line or for what it runs.
        if self.processes.get(&self.root).is_some_and(Process::waits) {
            self.ignoring = None;
        } else if let Some(steps) = &mut self.ignoring {
            *steps += 1;
            if *steps > PATIENCE {
                self.processes.remove(&self.root);
            }
        }
    }
    /// The login shell ended. False if it cannot start again.
    fn restart(&mut self) -> bool {
        self.processes.clear();
        self.ignoring = None;
        {
            let mut k = self.host.kernel.borrow();
            k.table.clear();
            k.terminal.reset();
            k.terminal.flush_input();
            k.print("\n[shell restarted]\n");
        }
        if let Err(e) = self.boot() {
            self.halted = true;
            self.host
                .kernel
                .borrow()
                .print(&format!("[computer halted: {e}]\n"));
            return false;
        }
        true
    }
    /// One slice for one process. True if anything happened.
    fn step(&mut self, pid: i32, process: Process) -> bool {
        let leave = match process.step() {
            Progress::Computing(turn) => {
                self.processes.insert(pid, Process::Computing(turn));
                return true;
            }
            Progress::Moved(p) => {
                self.processes.insert(pid, Process::Ready(p));
                return true;
            }
            Progress::Waiting(p) => {
                self.processes.insert(pid, Process::Ready(p));
                return false;
            }
            Progress::Starting(exec) => {
                let name = exec.args.first().map(|a| String::from_utf8_lossy(a));
                if name.is_some_and(|n| !programs::ready(&n)) {
                    self.processes.insert(pid, Process::Starting(exec));
                    return false;
                }
                return self.start(pid, exec);
            }
            Progress::Fork(p) => return self.fork(pid, p),
            Progress::Left(leave) => leave,
        };
        match leave {
            Leave::Exit(status) => self.host.kernel.borrow().exit(pid, status),
            Leave::Exec(exec) => {
                if let Some(entry) = self.host.kernel.borrow().table.get_mut(&pid) {
                    entry.fds.retain(|_, f| !f.cloexec);
                    // The new program starts without the old one's handlers.
                    if entry.on_interrupt == Handling::Handle {
                        entry.on_interrupt = Handling::Default;
                    }
                    (entry.on_resize, entry.pending) = (false, 0);
                    entry.interrupt = false;
                }
                if pid == self.root {
                    self.host.kernel.borrow().login = false;
                }
                self.processes.insert(pid, Process::Starting(exec));
            }
        }
        true
    }
    fn start(&mut self, pid: i32, exec: Exec) -> bool {
        match Wasm::start(&self.host, pid, exec) {
            Ok(p) => drop(self.processes.insert(pid, Process::Ready(p))),
            Err(e) => {
                let mut k = self.host.kernel.borrow();
                k.print(&format!("cannot start: {e:#}\n"));
                k.exit(pid, 126 << 8);
            }
        }
        true
    }
    fn fork(&mut self, pid: i32, mut parent: Box<Wasm>) -> bool {
        let child = self.free_pid();
        let full = self.host.kernel.borrow().live() >= PROCESSES;
        let copy = if full {
            None
        } else {
            parent.fork(&self.host, child).ok()
        };
        let result = if let Some(copy) = copy {
            let mut k = self.host.kernel.borrow();
            if let Some(entry) = k.table.get(&pid) {
                let entry = Entry {
                    parent: pid,
                    fds: entry.fds.clone(),
                    status: None,
                    on_interrupt: entry.on_interrupt,
                    on_resize: entry.on_resize,
                    pending: 0,
                    interrupt: false,
                };
                k.table.insert(child, entry);
            }
            self.processes.insert(child, Process::Ready(copy));
            child
        } else {
            -EAGAIN
        };
        if parent.forked(result).is_ok() {
            self.processes.insert(pid, Process::Ready(parent));
        }
        true
    }
}
