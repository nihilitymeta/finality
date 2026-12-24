//! In-game computers: a real shell and its programs as sandboxed WebAssembly processes over a
//! virtual disk. See README.md.
use finality_vfs::Filesystem;
use kernel::{Desc, EAGAIN, Entry, Fd, Kernel, Locked, SIGINT};
use process::{Exec, Host, Leave, Process, Progress, State, Wasm};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use wasmtime::Linker;

mod kernel;
mod process;
mod programs;
mod worker;
pub use programs::available;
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

/// One computer: a login shell and whatever it started. Belongs to one thread.
pub struct Computer {
    host: Host,
    processes: BTreeMap<i32, Process>,
    next_pid: i32,
    root: i32,
    /// Counts steps since an unanswered Ctrl+C.
    ignoring: Option<u32>,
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
            next_pid: 1,
            root: 0,
            ignoring: None,
        };
        computer.boot()?;
        Ok(computer)
    }
    fn boot(&mut self) -> Result<(), String> {
        self.next_pid += 1;
        self.root = self.next_pid;
        let terminal = Fd {
            desc: Arc::new(Desc::Terminal),
            cloexec: false,
        };
        let entry = Entry {
            parent: -1,
            fds: (0..3).map(|fd| (fd, terminal.clone())).collect(),
            status: None,
            ignores_int: false,
        };
        self.host.kernel.borrow().table.insert(self.root, entry);
        let env = [
            "PATH=/bin",
            "HOME=/",
            "USER=user",
            "PS1=$ ",
            "PS2=> ",
            "TERM=dumb",
            "COLUMNS=52",
            "LINES=15",
        ];
        let exec = Exec {
            args: ["sh", "-i"].map(|a| a.as_bytes().to_vec()).to_vec(),
            env: env.map(|v| v.as_bytes().to_vec()).to_vec(),
        };
        let shell = Wasm::start(&self.host, self.root, true, exec).map_err(|e| format!("{e:#}"))?;
        self.processes.insert(self.root, Process::Ready(shell));
        Ok(())
    }

    /// Text typed at the terminal; lines end with a newline. False if too much is waiting.
    pub fn type_text(&mut self, text: &str) -> bool {
        self.host.kernel.borrow().type_text(text)
    }
    /// Ctrl+D.
    pub fn end_input(&mut self) {
        self.host.kernel.borrow().eof = true;
    }
    /// Ctrl+C: end the current command, or drop half-typed input. Variables, files and
    /// background jobs stay.
    pub fn interrupt(&mut self) {
        let mut k = self.host.kernel.borrow();
        k.input.clear();
        k.eof = false;
        let ended: Vec<i32> = k
            .table
            .iter()
            .filter(|(pid, e)| **pid != self.root && e.status.is_none() && !e.ignores_int)
            .map(|(pid, _)| *pid)
            .collect();
        for pid in ended {
            self.processes.remove(&pid);
            k.exit(pid, SIGINT);
        }
        k.interrupt = true;
        self.ignoring = Some(0);
        if let Some(Process::Ready(shell)) = self.processes.get_mut(&self.root)
            && shell.waiting.is_some()
        {
            shell.signal = true;
            k.interrupt = false;
            self.ignoring = None;
        }
    }
    /// Take what was printed since the last call.
    pub fn output(&mut self) -> String {
        let bytes = std::mem::take(&mut self.host.kernel.borrow().output);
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
    /// Only the login shell is left, waiting for a line.
    pub fn at_rest(&self) -> bool {
        self.processes.len() == 1 && self.host.kernel.borrow().input.is_empty()
    }
    /// Live processes and the memory they hold, in bytes.
    pub fn usage(&self) -> (usize, usize) {
        (
            self.processes.len(),
            self.host.memory_used.load(Ordering::Relaxed),
        )
    }

    /// Give every process its turn until `limit` has passed or all wait.
    pub fn run(&mut self, limit: Duration) -> Turn {
        let start = Instant::now();
        loop {
            let mut moved = false;
            for pid in self.processes.keys().copied().collect::<Vec<_>>() {
                if let Some(process) = self.processes.remove(&pid) {
                    moved |= self.step(pid, process);
                }
            }
            self.bury();
            if !self.processes.contains_key(&self.root) && !self.restart() {
                return Turn::Idle(None);
            }
            if !moved {
                return Turn::Idle(self.wakes_in());
            }
            if start.elapsed() >= limit {
                return Turn::Busy;
            }
        }
    }
    fn wakes_in(&self) -> Option<u64> {
        let now = self.host.kernel.borrow().now();
        let sleeping = self.processes.values().filter_map(|p| match p {
            Process::Ready(p) => match p.waiting {
                Some(process::Action::Sleep(until)) => Some((until - now).max(0) as u64),
                _ => None,
            },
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
        if let Some(steps) = &mut self.ignoring {
            *steps += 1;
            if !k.interrupt {
                self.ignoring = None;
            } else if *steps > PATIENCE {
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
            k.interrupt = false;
            k.print("\n[shell restarted]\n");
        }
        if let Err(e) = self.boot() {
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
            Progress::Fork(p) => return self.fork(pid, p),
            Progress::Left(leave) => leave,
        };
        match leave {
            Leave::Exit(status) => self.host.kernel.borrow().exit(pid, status),
            Leave::Exec(exec) => {
                if let Some(entry) = self.host.kernel.borrow().table.get_mut(&pid) {
                    entry.fds.retain(|_, f| !f.cloexec);
                }
                match Wasm::start(&self.host, pid, false, exec) {
                    Ok(p) => drop(self.processes.insert(pid, Process::Ready(p))),
                    Err(e) => {
                        let mut k = self.host.kernel.borrow();
                        k.print(&format!("cannot start: {e:#}\n"));
                        k.exit(pid, 126 << 8);
                    }
                }
            }
        }
        true
    }
    fn fork(&mut self, pid: i32, mut parent: Box<Wasm>) -> bool {
        self.next_pid += 1;
        let child = self.next_pid;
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
                    ignores_int: entry.ignores_int,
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
