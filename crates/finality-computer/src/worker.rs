//! Computers run on a few background threads, never on the server's. Each thread takes turns
//! between its computers, and no computer gets more than its share of time.
use crate::{Computer, Disks, Input, Screen, Turn, prepare, programs};
use finality_vfs::Filesystem;
use std::collections::{HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{
    Receiver, RecvTimeoutError, Sender, SyncSender, TrySendError, channel, sync_channel,
};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Saves the disk, on a computer's thread.
pub type Save = Box<dyn FnMut(&Filesystem) -> Result<(), String> + Send>;

/// A computer's turn before the next one's.
const TURN: Duration = Duration::from_millis(2);
/// Processor time a computer can save up, in seconds, and what it gets back per second.
const CREDIT: f64 = 1.0;
const SHARE: f64 = 0.2;
/// The screen is passed on, and changed files are saved, no more often than this while busy.
const SHOW_EVERY: Duration = Duration::from_millis(40);
const SAVE_EVERY: Duration = Duration::from_secs(2);
/// After a failed save, and how often to try when the computer is turned off.
const RETRY_SAVE: Duration = Duration::from_secs(5);
const LAST_TRIES: u32 = 3;
/// Commands a thread has waiting; more are refused.
const COMMANDS: usize = 1024;
/// Commands before the computers have a turn.
const AT_ONCE: usize = 64;
/// The same in time.
const COMMANDS_TIME: Duration = Duration::from_millis(4);
const CLOSE_LIMIT: Duration = Duration::from_secs(3);
const OUTPUT_BYTES: usize = 64 * 1024;

enum Command {
    Open(u64, Box<Filesystem>, Save, Option<Box<dyn Disks>>),
    Input(u64, Input),
    Resize(u64, u16, u16),
    Scroll(u64, i32),
    Print(u64, String),
    Close(u64, Sender<Result<(), String>>),
}
/// What changed at a computer since it was last asked.
#[derive(Default)]
pub struct Event {
    pub computer: u64,
    /// The screen, if it changed.
    pub screen: Option<Screen>,
    /// What programs printed, unprocessed; the last part if it was much.
    pub output: String,
    /// Programs are running or sleeping; turning the computer off would end them.
    pub working: bool,
    /// It could not start or broke down, and is off.
    pub off: bool,
    /// It broke down with unsaved changes, perhaps.
    lost: bool,
}
/// The latest news of each computer: bounded, however slowly it is collected.
#[derive(Default)]
struct News {
    waiting: Mutex<HashMap<u64, Event>>,
    arrived: Condvar,
}
impl News {
    fn lock(&self) -> MutexGuard<'_, HashMap<u64, Event>> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }
    fn tell(&self, event: Event) {
        let mut waiting = self.lock();
        let known = waiting.entry(event.computer).or_default();
        known.computer = event.computer;
        known.working = event.working;
        known.off |= event.off;
        known.lost |= event.lost;
        if event.screen.is_some() {
            known.screen = event.screen;
        }
        known.output += &event.output;
        let extra = known.output.len().saturating_sub(OUTPUT_BYTES);
        if extra > 0 {
            let cut = known.output.ceil_char_boundary(extra);
            known.output.drain(..cut);
        }
        self.arrived.notify_all();
    }
}

struct Thread {
    commands: SyncSender<Command>,
    handle: JoinHandle<()>,
}
pub struct Computers {
    threads: Vec<Thread>,
    /// Which thread runs a computer.
    places: HashMap<u64, usize>,
    /// Broke down, until they are closed.
    lost: HashSet<u64>,
    /// Could not be told to close yet, and where they are.
    unclosed: Vec<(u64, usize)>,
    news: Arc<News>,
}
impl Computers {
    /// `threads`: how many cores computers may use at most.
    pub fn start(threads: usize) -> std::io::Result<Self> {
        programs::preload();
        let news = Arc::new(News::default());
        let threads = (0..threads.max(1)).map(|_| thread(news.clone()));
        Ok(Self {
            threads: threads.collect::<Result<_, _>>()?,
            places: HashMap::new(),
            lost: HashSet::new(),
            unclosed: Vec::new(),
            news,
        })
    }
    fn send(&self, computer: u64, command: Command) -> bool {
        let thread = self.places.get(&computer);
        thread.is_some_and(|&t| self.threads[t].commands.try_send(command).is_ok())
    }
    /// Turn a computer on. False if that is not possible now; otherwise it reports how it went.
    /// `disks`: what `/bin/recover` sees.
    pub fn open(
        &mut self,
        computer: u64,
        disk: Filesystem,
        save: Save,
        disks: Option<Box<dyn Disks>>,
    ) -> bool {
        let load = |t: &usize| self.places.values().filter(|p| *p == t).count();
        let place = (0..self.threads.len()).min_by_key(load).unwrap_or(0);
        self.places.insert(computer, place);
        let open = Command::Open(computer, Box::new(disk), save, disks);
        let sent = self.send(computer, open);
        if !sent {
            self.places.remove(&computer);
        }
        sent
    }
    /// False if the computer is off or has too much to do already.
    pub fn input(&self, computer: u64, input: Input) -> bool {
        self.send(computer, Command::Input(computer, input))
    }
    pub fn resize(&self, computer: u64, rows: u16, cols: u16) -> bool {
        self.send(computer, Command::Resize(computer, rows, cols))
    }
    pub fn scroll(&self, computer: u64, by: i32) -> bool {
        self.send(computer, Command::Scroll(computer, by))
    }
    /// Show a message on the computer's screen.
    pub fn print(&self, computer: u64, text: &str) -> bool {
        self.send(computer, Command::Print(computer, text.into()))
    }
    /// End the computer's programs, save its disk and turn it off. Waits for that; an error says
    /// why the last changes are not saved.
    pub fn close(&mut self, computer: u64) -> Result<(), String> {
        if self.lost.remove(&computer) {
            return Err(BROKEN.into());
        }
        let Some(place) = self.places.remove(&computer) else {
            return Ok(());
        };
        let deadline = Instant::now() + CLOSE_LIMIT;
        let (done, wait) = channel();
        let mut command = Command::Close(computer, done);
        let gone = || Err("its thread stopped".to_owned());
        let late = || Err("it did not answer in time".to_owned());
        // Must arrive even if much is waiting.
        loop {
            match self.threads[place].commands.try_send(command) {
                Ok(()) => break,
                Err(TrySendError::Disconnected(_)) => return gone(),
                Err(TrySendError::Full(_)) if Instant::now() >= deadline => {
                    self.unclosed.push((computer, place));
                    return late();
                }
                Err(TrySendError::Full(back)) => command = back,
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        match wait.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(result) => result,
            Err(RecvTimeoutError::Disconnected) => gone(),
            Err(RecvTimeoutError::Timeout) => late(),
        }
    }
    /// What changed since the last call.
    pub fn events(&mut self) -> Vec<Event> {
        for (n, thread) in self.threads.iter_mut().enumerate() {
            if thread.handle.is_finished() {
                // Should not happen. Its computers are lost, back to their last saved disk.
                for (&computer, _) in self.places.iter().filter(|(_, t)| **t == n) {
                    self.news.tell(crashed(computer));
                }
                self.places.retain(|_, t| *t != n);
                if let Ok(new) = self::thread(self.news.clone()) {
                    *thread = new;
                }
            }
        }
        self.unclosed.retain(|&(computer, place)| {
            let command = Command::Close(computer, channel().0);
            let sent = self.threads[place].commands.try_send(command);
            matches!(sent, Err(TrySendError::Full(_)))
        });
        let events = std::mem::take(&mut *self.news.lock());
        for (id, event) in events.iter().filter(|(_, e)| e.off) {
            if self.places.remove(id).is_some() && event.lost {
                self.lost.insert(*id);
            }
        }
        events.into_values().collect()
    }
    /// The same, waiting for something if there is nothing yet.
    pub fn wait(&mut self, limit: Duration) -> Vec<Event> {
        let waiting = self.news.lock();
        if waiting.is_empty() {
            drop(self.news.arrived.wait_timeout(waiting, limit));
        } else {
            drop(waiting);
        }
        self.events()
    }
}
fn thread(news: Arc<News>) -> std::io::Result<Thread> {
    let (commands, rx) = sync_channel(COMMANDS);
    let thread = std::thread::Builder::new().name("computers".into());
    let handle = thread
        .stack_size(4 << 20)
        .spawn(move || serve(&rx, &news))?;
    Ok(Thread { commands, handle })
}
const BROKEN: &str = "it broke down; its files are as last saved";
fn crashed(computer: u64) -> Event {
    let text = "[the computer broke down; files are as last saved]";
    Event {
        computer,
        screen: Some(Screen::message(text)),
        output: text.into(),
        off: true,
        lost: true,
        ..Event::default()
    }
}

struct Running {
    computer: Computer,
    save: Save,
    /// The disk's state that is saved.
    saved: u64,
    /// When it may be saved again.
    save_from: Instant,
    /// Told the player that saving fails.
    complained: bool,
    show_from: Instant,
    shown: Option<u64>,
    working: bool,
    /// Processor time left, in seconds.
    credit: f64,
    refilled: Instant,
    turn: Turn,
    since: Instant,
}
impl Running {
    fn new(computer: Computer, save: Save) -> Self {
        let now = Instant::now();
        Self {
            computer,
            save,
            saved: 0,
            save_from: now,
            complained: false,
            show_from: now,
            shown: None,
            working: false,
            credit: CREDIT,
            refilled: now,
            turn: Turn::Busy,
            since: now,
        }
    }
    /// When it can go on; `None`: not without a command.
    fn due(&mut self, now: Instant) -> Option<Duration> {
        let earned = (now - self.refilled).as_secs_f64() * SHARE;
        self.credit = (self.credit + earned).min(CREDIT);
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
    fn unsaved(&self) -> bool {
        self.computer.changes() != self.saved
    }
    fn save(&mut self) -> Result<(), String> {
        if !self.unsaved() {
            return Ok(());
        }
        let (disk, changes) = self.computer.disk();
        let result = (self.save)(&disk);
        let now = Instant::now();
        match &result {
            Ok(()) => {
                self.saved = changes;
                self.save_from = now + SAVE_EVERY;
                if std::mem::take(&mut self.complained) {
                    self.computer.print("\n[files are saved again]\n");
                }
            }
            Err(e) => {
                self.save_from = now + RETRY_SAVE;
                if !std::mem::replace(&mut self.complained, true) {
                    self.computer
                        .print(&format!("\n[files not saved, trying again: {e}]\n"));
                }
            }
        }
        result
    }
    fn close(mut self) -> Result<(), String> {
        let mut result = self.save();
        for _ in 1..LAST_TRIES {
            if result.is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
            result = self.save();
        }
        result
    }
    /// Do something at the expense of the computer's time.
    fn charged(&mut self, work: impl FnOnce(&mut Self)) {
        let start = Instant::now();
        work(self);
        self.credit -= start.elapsed().as_secs_f64();
    }
    fn turn(&mut self) {
        let start = Instant::now();
        if self.credit > 0.0 && self.due(start) == Some(Duration::ZERO) {
            self.turn = self.computer.run(TURN);
            self.since = Instant::now();
            self.credit -= (self.since - start).as_secs_f64();
        }
    }
    /// Save and show what is due.
    fn report(&mut self, id: u64, news: &News) {
        let now = Instant::now();
        let rest = self.computer.at_rest();
        // At the prompt at once, except after a failure.
        if self.unsaved() && (now >= self.save_from || rest && !self.complained) {
            let _ = self.save();
        }
        let changed = self.shown != Some(self.computer.screen_changes());
        if !changed && self.working != rest || self.turn == Turn::Busy && now < self.show_from {
            return;
        }
        let output = self.computer.output();
        if !output.is_empty() {
            // Programs that waited for the screen can go on.
            self.turn = Turn::Busy;
        }
        let screen = changed.then(|| {
            let (screen, number) = self.computer.screen();
            self.shown = Some(number);
            screen
        });
        self.working = !rest;
        self.show_from = now + SHOW_EVERY;
        news.tell(Event {
            computer: id,
            screen,
            output,
            working: self.working,
            ..Event::default()
        });
    }
}

/// Run a part that may break down without taking the other computers along.
fn guarded<T>(
    running: &mut HashMap<u64, Running>,
    id: u64,
    news: &News,
    part: impl FnOnce(&mut Running) -> T,
) -> Option<T> {
    let r = running.get_mut(&id)?;
    let result = catch_unwind(AssertUnwindSafe(|| part(r)));
    if result.is_err()
        && let Some(r) = running.remove(&id)
    {
        // Dropping it may fail as well.
        let _ = catch_unwind(AssertUnwindSafe(|| drop(r)));
        news.tell(crashed(id));
    }
    result.ok()
}

fn serve(commands: &Receiver<Command>, news: &News) {
    let linker = prepare();
    let mut running: HashMap<u64, Running> = HashMap::new();
    loop {
        let now = Instant::now();
        let next = running.values_mut().flat_map(|r| {
            let save = r
                .unsaved()
                .then(|| r.save_from.saturating_duration_since(now));
            [r.due(now), save]
        });
        let command = match next.flatten().min() {
            None => commands.recv().map_err(|_| RecvTimeoutError::Disconnected),
            Some(wait) => commands.recv_timeout(wait),
        };
        let first = match command {
            Ok(command) => Some(command),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        let batch = first.into_iter().chain(commands.try_iter());
        let begin = Instant::now();
        for command in batch.take(AT_ONCE) {
            let (id, act): (u64, Box<dyn FnOnce(&mut Computer)>) = match command {
                Command::Input(id, input) => (id, Box::new(|c| c.input(input))),
                Command::Resize(id, rows, cols) => (id, Box::new(move |c| c.resize(rows, cols))),
                Command::Scroll(id, by) => (id, Box::new(move |c| c.scroll(by))),
                Command::Print(id, text) => (id, Box::new(move |c| c.print(&text))),
                Command::Close(id, done) => {
                    let closing = running.remove(&id).map(|r| {
                        let result = catch_unwind(AssertUnwindSafe(|| r.close()));
                        result.unwrap_or_else(|_| Err("it broke down".into()))
                    });
                    let lost = news.lock().remove(&id).is_some_and(|e| e.lost);
                    let closed = if lost { Err(BROKEN.into()) } else { Ok(()) };
                    let _ = done.send(closing.unwrap_or(closed));
                    continue;
                }
                Command::Open(id, disk, save, disks) => {
                    let computer = linker.as_ref().map_err(Clone::clone);
                    match computer.and_then(|l| Computer::new(l, *disk)) {
                        Ok(mut computer) => {
                            if let Some(disks) = disks {
                                computer.connect(disks);
                            }
                            drop(running.insert(id, Running::new(computer, save)));
                        }
                        Err(e) => news.tell(Event {
                            computer: id,
                            screen: Some(Screen::message(&e)),
                            output: e,
                            off: true,
                            ..Event::default()
                        }),
                    }
                    continue;
                }
            };
            guarded(&mut running, id, news, |r| {
                r.charged(|r| act(&mut r.computer));
                r.turn = Turn::Busy;
            });
            if begin.elapsed() >= COMMANDS_TIME {
                break;
            }
        }
        for id in running.keys().copied().collect::<Vec<_>>() {
            guarded(&mut running, id, news, |r| {
                r.turn();
                r.charged(|r| r.report(id, news));
            });
        }
    }
    for (_, r) in running {
        let _ = catch_unwind(AssertUnwindSafe(|| r.close()));
    }
}
