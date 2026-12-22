// Reuse the example without making the experimental supervisor public API.
#[cfg(unix)]
#[path = "../examples/computer_foundations.rs"]
mod example;

#[cfg(unix)]
#[test]
fn trusted_offline_example() {
    example::test_run(std::path::Path::new(env!("CARGO_BIN_EXE_player-worker")));
}
