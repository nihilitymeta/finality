//! All computers of a server run on one background thread, so together they use at most one core
//! and never hold up a tick. Lines are run in the order they arrive.
use crate::{Limits, Program, Shell};
use finality_vfs::Filesystem;
use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::time::Duration;

static WASM: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/ash.wasm"));

/// Whether this build contains the shell (`build-wasm.sh`).
pub fn available() -> bool {
    !WASM.is_empty()
}

enum Command {
    Open(u64, Filesystem),
    Line(u64, String),
    Interrupt(u64),
    Close(u64),
}
/// The answer to one `open`, `line` or `interrupt`.
pub struct Event {
    pub computer: u64,
    pub output: String,
    /// The whole disk, if the command changed it.
    pub disk: Option<Filesystem>,
}
pub struct Computers {
    commands: Sender<Command>,
    events: Receiver<Event>,
}
impl Computers {
    pub fn start() -> std::io::Result<Self> {
        let (commands, rx) = channel();
        let (tx, events) = channel();
        std::thread::Builder::new()
            .name("computers".into())
            .stack_size(4 << 20)
            .spawn(move || serve(&rx, &tx))?;
        Ok(Self { commands, events })
    }
    // A send fails only if the thread died; `next` reports that.
    pub fn open(&self, computer: u64, disk: Filesystem) {
        let _ = self.commands.send(Command::Open(computer, disk));
    }
    pub fn line(&self, computer: u64, line: String) {
        let _ = self.commands.send(Command::Line(computer, line));
    }
    pub fn interrupt(&self, computer: u64) {
        let _ = self.commands.send(Command::Interrupt(computer));
    }
    pub fn close(&self, computer: u64) {
        let _ = self.commands.send(Command::Close(computer));
    }
    /// The next finished command, waiting at most `wait`. `Err` once the thread is gone.
    pub fn next(&self, wait: Duration) -> Result<Option<Event>, ()> {
        use std::sync::mpsc::RecvTimeoutError;
        if wait.is_zero() {
            return match self.events.try_recv() {
                Ok(e) => Ok(Some(e)),
                Err(TryRecvError::Empty) => Ok(None),
                Err(TryRecvError::Disconnected) => Err(()),
            };
        }
        match self.events.recv_timeout(wait) {
            Ok(e) => Ok(Some(e)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(()),
        }
    }
}

fn serve(commands: &Receiver<Command>, events: &Sender<Event>) {
    let program = if WASM.is_empty() {
        Err("this build has no shell: run crates/finality-ash/build-wasm.sh".to_owned())
    } else {
        Program::new(WASM).map_err(|e| format!("shell unavailable: {e}"))
    };
    let mut shells: HashMap<u64, (Shell, Filesystem)> = HashMap::new();
    while let Ok(command) = commands.recv() {
        let (computer, output) = match command {
            Command::Close(id) => {
                shells.remove(&id);
                continue;
            }
            Command::Open(id, disk) => {
                let made = program.as_ref().map_err(Clone::clone).and_then(|p| {
                    Shell::new(p, disk.clone(), Limits::default()).map_err(|e| e.to_string())
                });
                let output = match made {
                    Ok(mut shell) => {
                        let prompt = shell.settle();
                        shells.insert(id, (shell, disk));
                        prompt
                    }
                    Err(e) => format!("{e}\n"),
                };
                (id, output)
            }
            Command::Line(id, line) => match shells.get_mut(&id) {
                Some((shell, _)) => (id, shell.run(&line)),
                None => (id, "computer is off\n".into()),
            },
            Command::Interrupt(id) => match shells.get_mut(&id) {
                Some((shell, _)) => (id, shell.ctrl_c()),
                None => (id, String::new()),
            },
        };
        let disk = shells.get_mut(&computer).and_then(|(shell, last)| {
            let now = shell.filesystem();
            (now != *last).then(|| last.clone_from(&now)).map(|()| now)
        });
        let event = Event {
            computer,
            output,
            disk,
        };
        if events.send(event).is_err() {
            return;
        }
    }
}
