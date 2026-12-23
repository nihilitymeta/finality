//! `ASH_WASM=path cargo run`: an interactive session on an empty in-memory disk.
use finality_ash_spike::{Limits, Program, Shell};
use std::io::{BufRead, Write};
fn main() {
    let path = std::env::var("ASH_WASM").expect("ASH_WASM: path to ash.wasm (see build.sh)");
    let program = Program::new(&std::fs::read(path).unwrap()).unwrap();
    let mut shell = Shell::new(&program, Default::default(), Limits::default()).unwrap();
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        let t = std::time::Instant::now();
        let out = shell.run(&line);
        println!("{line}\n{out}");
        if std::env::var_os("ASH_TIME").is_some() {
            println!("   [{:?}]", t.elapsed());
        }
        std::io::stdout().flush().unwrap();
    }
}
