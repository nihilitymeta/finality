//! Offline, trusted-fixture-only demonstration; not an in-game API or a sandbox.
#[path = "../src/player_worker.rs"]
mod player_worker;

use finality_shell::execute::{CommandError, Commands, Output, execute};
use std::{path::Path, time::Duration};

struct FixtureCommands;
impl Commands for FixtureCommands {
    fn run(
        &mut self,
        words: &[String],
        input: &[u8],
        out: &mut dyn Output,
        _: &mut dyn Output,
    ) -> Result<i32, CommandError> {
        match (words[0].as_str(), &words[1..]) {
            ("emit", [text]) => out.write(text.as_bytes()).map_err(|_| CommandError)?,
            ("copy", []) => out.write(input).map_err(|_| CommandError)?,
            _ => return Err(CommandError),
        }
        Ok(0)
    }
}

fn run(worker: &Path) -> Result<(), String> {
    // All shell text, capabilities, and Luau source are developer-owned constants.
    let pipeline =
        finality_shell::parse("emit 'hello computer' | copy").map_err(|e| e.to_string())?;
    let result = execute(&pipeline, b"", &mut FixtureCommands).map_err(|e| format!("{e:?}"))?;
    if result.stdout != b"hello computer" || result.statuses != [0, 0] || !result.stderr.is_empty()
    {
        return Err(format!("unexpected shell result: {result:?}"));
    }
    println!(
        "shell: {} (statuses {:?})",
        String::from_utf8_lossy(&result.stdout),
        result.statuses
    );
    let outcome = player_worker::execute(worker, b"local answer = 6 * 7", Duration::from_secs(10));
    if outcome != player_worker::ResultCode::Complete {
        return Err(format!("worker: {outcome:?}"));
    }
    println!("worker: {outcome:?} (return values are discarded)");
    Ok(())
}

#[cfg(not(test))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let worker = std::env::args_os()
        .nth(1)
        .ok_or("pass the trusted player-worker executable path")?;
    run(Path::new(&worker)).map_err(Into::into)
}

#[cfg(test)]
pub(crate) fn test_run(worker: &Path) {
    run(worker).expect("trusted example should complete");
}
