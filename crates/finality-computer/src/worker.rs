//! Computers run on a few background threads, never on the server's. Each thread takes turns
//! between its computers, and no computer gets more than its share of time.
use crate::{Computer, Turn, prepare, programs};
use finality_vfs::Filesystem;
use std::collections::HashMap;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

/// Saves the disk; the error is shown on the screen.
pub type Save = Box<dyn FnMut(&Filesystem) -> Result<(), String> + Send>;

/// A computer's turn before the next one's.
const TURN: Duration = Duration::from_millis(2);
/// Processor time a computer can save up, and gets back per second.
const CREDIT: Duration = Duration::from_millis(1000);
const SHARE: f64 = 0.2;
/// Output is passed on, and changed files are saved, no more often than this while busy.
const SHOW_EVERY: Duration = Duration::from_millis(40);
const SAVE_EVERY: Duration = Duration::from_secs(2);

enum Command {
    Open(u64, Filesystem, Save),
    Type(u64, String),
    EndInput(u64),
    Interrupt(u64),
    Close(u64, Sender<()>),
}
pub struct Event {
    pub computer: u64,
    pub output: String,
    /// Programs are running or sleeping; turning the computer off would end them.
    pub working: bool,
}
pub struct Computers {
    threads: Vec<Sender<Command>>,
    /// Which thread runs a computer.
    places: HashMap<u64, usize>,
    events: Receiver<Event>,
}
impl Computers {
    /// `threads`: how many cores computers may use at most.
    pub fn start(threads: usize) -> std::io::Result<Self> {
        programs::preload();
        let (tx, events) = channel();
        let mut started = Vec::new();
        for n in 0..threads.max(1) {
            let (commands, rx) = channel();
            let tx = tx.clone();
            std::thread::Builder::new()
                .name(format!("computers {n}"))
                .stack_size(4 << 20)
                .spawn(move || serve(&rx, &tx))?;
            started.push(commands);
        }
        Ok(Self {
            threads: started,
            places: HashMap::new(),
            events,
        })
    }
    fn send(&self, computer: u64, command: Command) -> bool {
        let thread = self.places.get(&computer);
        thread.is_some_and(|&t| self.threads[t].send(command).is_ok())
    }
    /// Turn a computer on. `save` runs on a background thread.
    pub fn open(&mut self, computer: u64, disk: Filesystem, save: Save) {
        let load = |t: &usize| self.places.values().filter(|p| *p == t).count();
        let place = (0..self.threads.len()).min_by_key(load).unwrap_or(0);
        self.places.insert(computer, place);
        self.send(computer, Command::Open(computer, disk, save));
    }
    /// False if the computer is off.
    pub fn type_text(&self, computer: u64, text: String) -> bool {
        self.send(computer, Command::Type(computer, text))
    }
    pub fn end_input(&self, computer: u64) -> bool {
        self.send(computer, Command::EndInput(computer))
    }
    pub fn interrupt(&self, computer: u64) -> bool {
        self.send(computer, Command::Interrupt(computer))
    }
    /// End the computer's programs, save its disk and turn it off. Waits for that.
    pub fn close(&mut self, computer: u64) {
        let (done, wait) = channel();
        if self.send(computer, Command::Close(computer, done)) {
            let _ = wait.recv_timeout(Duration::from_secs(10));
        }
        self.places.remove(&computer);
    }
    /// What happened since the last call. A computer whose thread failed never answers.
    pub fn events(&self) -> impl Iterator<Item = Event> {
        self.events.try_iter()
    }
    pub fn wait(&self, limit: Duration) -> Option<Event> {
        self.events.recv_timeout(limit).ok()
    }
}

struct Running {
    computer: Computer,
    save: Save,
    saved: u64,
    last_save: Instant,
    last_show: Instant,
    working: bool,
    /// Processor time left.
    credit: f64,
    refilled: Instant,
    turn: Turn,
    since: Instant,
}
impl Running {
    /// When it can go on; `None`: not without a command.
    fn due(&mut self, now: Instant) -> Option<Duration> {
        let earned = (now - self.refilled).as_secs_f64() * SHARE;
        self.credit = (self.credit + earned).min(CREDIT.as_secs_f64());
        self.refilled = now;
        let wait = match self.turn {
            Turn::Busy => Duration::ZERO,
            Turn::Idle(Some(ms)) => Duration::from_millis(ms).saturating_sub(now - self.since),
            Turn::Idle(None) => return None,
        };
        if self.credit > 0.0 {
            Some(wait)
        } else {
            Some(wait.max(Duration::from_millis(10)))
        }
    }
    fn save(&mut self) {
        if self.computer.changes() == self.saved {
            return;
        }
        let (disk, changes) = self.computer.disk();
        self.saved = changes;
        self.last_save = Instant::now();
        if let Err(e) = (self.save)(&disk) {
            let text = format!("\n[files not saved: {e}]\n");
            self.computer.host.kernel.borrow().print(&text);
        }
    }
    /// Save and show what is due.
    fn report(&mut self, id: u64, events: &Sender<Event>) {
        let now = Instant::now();
        let quiet = self.turn != Turn::Busy;
        if quiet || now - self.last_save >= SAVE_EVERY {
            // A program that writes and sleeps in a loop is quiet all the time.
            if self.computer.at_rest() || now - self.last_save >= SAVE_EVERY {
                self.save();
            }
        }
        if !quiet && now - self.last_show < SHOW_EVERY {
            return;
        }
        let output = self.computer.output();
        let working = !self.computer.at_rest();
        if output.is_empty() && working == self.working {
            return;
        }
        self.working = working;
        self.last_show = now;
        let _ = events.send(Event {
            computer: id,
            output,
            working,
        });
    }
}

fn serve(commands: &Receiver<Command>, events: &Sender<Event>) {
    let linker = prepare();
    let mut running: HashMap<u64, Running> = HashMap::new();
    loop {
        let now = Instant::now();
        let mut next = running.values_mut().filter_map(|r| r.due(now)).min();
        // Unsaved changes of a waiting program still have to reach the disk.
        if running.values().any(|r| r.computer.changes() != r.saved) {
            next = Some(next.unwrap_or(SAVE_EVERY).min(SAVE_EVERY));
        }
        let command = match next {
            None => commands.recv().map_err(|_| RecvTimeoutError::Disconnected),
            Some(wait) => commands.recv_timeout(wait),
        };
        let mut command = match command {
            Ok(command) => Some(command),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        while let Some(c) = command {
            obey(
                c,
                linker.as_ref().map_err(Clone::clone),
                &mut running,
                events,
            );
            command = commands.try_recv().ok();
        }
        for (&id, r) in &mut running {
            let start = Instant::now();
            if r.credit > 0.0 && r.due(start) == Some(Duration::ZERO) {
                r.turn = r.computer.run(TURN);
                r.since = Instant::now();
                r.credit -= (r.since - start).as_secs_f64();
            }
            r.report(id, events);
        }
    }
    for r in running.values_mut() {
        r.save();
    }
}

fn obey(
    command: Command,
    linker: Result<&std::sync::Arc<wasmtime::Linker<crate::process::State>>, String>,
    running: &mut HashMap<u64, Running>,
    events: &Sender<Event>,
) {
    let mut wake = |id: u64, act: &mut dyn FnMut(&mut Computer)| {
        if let Some(r) = running.get_mut(&id) {
            act(&mut r.computer);
            r.turn = Turn::Busy;
        }
    };
    match command {
        Command::Type(id, text) => wake(id, &mut |c| {
            if !c.type_text(&text) {
                let note = "\n[too much input waiting: the rest was dropped]\n";
                c.host.kernel.borrow().print(note);
            }
        }),
        Command::EndInput(id) => wake(id, &mut Computer::end_input),
        Command::Interrupt(id) => wake(id, &mut Computer::interrupt),
        Command::Close(id, done) => {
            if let Some(mut r) = running.remove(&id) {
                r.save();
            }
            let _ = done.send(());
        }
        Command::Open(id, disk, save) => match linker.and_then(|l| Computer::new(l, disk)) {
            Ok(computer) => {
                let now = Instant::now();
                let r = Running {
                    computer,
                    save,
                    saved: 0,
                    last_save: now,
                    last_show: now,
                    working: false,
                    credit: CREDIT.as_secs_f64(),
                    refilled: now,
                    turn: Turn::Busy,
                    since: now,
                };
                running.insert(id, r);
            }
            Err(e) => {
                let _ = events.send(Event {
                    computer: id,
                    output: format!("{e}\n"),
                    working: false,
                });
            }
        },
    }
}
