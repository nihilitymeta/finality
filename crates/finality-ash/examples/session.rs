//! `cargo run -p finality-ash --example session`: lines from stdin on an empty disk.
use finality_ash::Computers;
use std::io::BufRead;
fn main() {
    let host = Computers::start().unwrap();
    host.open(1, Default::default());
    let show = || {
        print!(
            "{}",
            host.next(std::time::Duration::MAX).unwrap().unwrap().output
        )
    };
    show();
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        println!("{line}");
        host.line(1, line);
        show();
    }
    println!();
}
