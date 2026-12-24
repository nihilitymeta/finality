//! `cargo run --release -p finality-computer --example session`: a computer with an empty disk.
use finality_computer::Computers;
use std::io::{BufRead, Write};
use std::time::Duration;
fn main() {
    let mut host = Computers::start(1).unwrap();
    host.open(1, Default::default(), Box::new(|_| Ok(())), None);
    let (tx, lines) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            let _ = tx.send(line);
        }
    });
    let mut last = std::time::Instant::now();
    loop {
        for event in host.wait(Duration::from_millis(20)) {
            print!("{}", event.output);
            let _ = std::io::stdout().flush();
            last = std::time::Instant::now();
        }
        match lines.try_recv() {
            Ok(line) => drop(host.input(1, finality_computer::Input::Text(line + "\n"))),
            Err(std::sync::mpsc::TryRecvError::Disconnected)
                if last.elapsed() > Duration::from_secs(1) =>
            {
                break;
            }
            Err(_) => {}
        }
    }
    println!();
}
