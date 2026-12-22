//! Synchronous, buffered execution over an injected command capability.

use crate::Pipeline;

/// Limits apply to manually constructed pipelines as well as parsed ones.
pub const MAX_STAGES: usize = 32;
pub const MAX_WORDS: usize = 256;
pub const MAX_WORD_BYTES: usize = 8192;
pub const MAX_STREAM_BYTES: usize = 65536;

/// Write-only bounded sink. Overflow remains sticky even if errors are ignored.
/// The executor owns the underlying state; a capability cannot reset it.
///
/// ```compile_fail
/// use finality_shell::execute::Output;
/// fn reset(out: &mut dyn Output) { *out = Default::default(); }
/// ```
pub trait Output {
    fn write(&mut self, bytes: &[u8]) -> Result<(), OutputLimit>;
}

#[derive(Debug, Default)]
struct Buffer {
    bytes: Vec<u8>,
    overflowed: bool,
}

impl Output for Buffer {
    fn write(&mut self, bytes: &[u8]) -> Result<(), OutputLimit> {
        if self.overflowed || bytes.len() > MAX_STREAM_BYTES - self.bytes.len() {
            self.overflowed = true;
            return Err(OutputLimit);
        }
        self.bytes.extend_from_slice(bytes);
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutputLimit;

/// Caller-provided command dispatch. No host capabilities are supplied by this crate.
/// Implementations must enforce their own resource/time limits and avoid unbounded allocation.
pub trait Commands {
    /// Return a command exit status, or `Err` for a dispatch/infrastructure failure.
    fn run(
        &mut self,
        words: &[String],
        input: &[u8],
        stdout: &mut dyn Output,
        stderr: &mut dyn Output,
    ) -> Result<i32, CommandError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecuteError {
    InvalidPipeline,
    LimitExceeded,
    UnsupportedRedirection,
    CommandFailed { stage: usize },
    OutputLimit { stage: usize },
}

#[derive(Debug, PartialEq, Eq)]
pub struct Execution {
    pub stdout: Vec<u8>,
    /// Concatenated stderr from all stages, in stage order.
    pub stderr: Vec<u8>,
    /// Exit status of each stage, including nonzero statuses.
    pub statuses: Vec<i32>,
}

/// Execute left to right, buffering each stage's stdout as the next stage's input.
/// All structural validation happens before dispatch. There is no rollback of capability
/// side effects if a later stage fails. Redirections are deliberately unsupported.
pub fn execute<C: Commands>(
    pipeline: &Pipeline,
    input: &[u8],
    commands: &mut C,
) -> Result<Execution, ExecuteError> {
    if pipeline.commands.is_empty() || pipeline.commands.iter().any(|c| c.words.is_empty()) {
        return Err(ExecuteError::InvalidPipeline);
    }
    if pipeline.commands.len() > MAX_STAGES || input.len() > MAX_STREAM_BYTES {
        return Err(ExecuteError::LimitExceeded);
    }
    let mut words = 0usize;
    let mut bytes = 0usize;
    for command in &pipeline.commands {
        if !command.redirections.is_empty() {
            return Err(ExecuteError::UnsupportedRedirection);
        }
        words = words.saturating_add(command.words.len());
        for word in &command.words {
            bytes = bytes.saturating_add(word.len());
        }
        if words > MAX_WORDS || bytes > MAX_WORD_BYTES {
            return Err(ExecuteError::LimitExceeded);
        }
    }
    let mut current = input.to_vec();
    let mut stderr = Buffer::default();
    let mut statuses = Vec::with_capacity(pipeline.commands.len());
    for (stage, command) in pipeline.commands.iter().enumerate() {
        let mut stdout = Buffer::default();
        let result = commands.run(&command.words, &current, &mut stdout, &mut stderr);
        if stdout.overflowed || stderr.overflowed {
            return Err(ExecuteError::OutputLimit { stage });
        }
        let status = result.map_err(|_| ExecuteError::CommandFailed { stage })?;
        statuses.push(status);
        current = stdout.bytes;
    }
    Ok(Execution {
        stdout: current,
        stderr: stderr.bytes,
        statuses,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Command, parse};

    #[derive(Default)]
    struct TestCommands {
        calls: usize,
    }
    impl Commands for TestCommands {
        fn run(
            &mut self,
            words: &[String],
            input: &[u8],
            out: &mut dyn Output,
            err: &mut dyn Output,
        ) -> Result<i32, CommandError> {
            self.calls += 1;
            match words[0].as_str() {
                "copy" => {
                    out.write(input).unwrap();
                    err.write(b"e").unwrap();
                    Ok(1)
                }
                "suffix" => {
                    out.write(input).unwrap();
                    out.write(words[1].as_bytes()).unwrap();
                    Ok(0)
                }
                "overflow" => {
                    let _ = out.write(&vec![0; MAX_STREAM_BYTES + 1]);
                    Ok(0)
                }
                "err-overflow" => {
                    let _ = err.write(&vec![0; MAX_STREAM_BYTES]);
                    Ok(0)
                }
                _ => Err(CommandError),
            }
        }
    }
    #[test]
    fn adversary_cannot_reset_overflow_by_rebinding_sinks() {
        struct Adversary;
        impl Commands for Adversary {
            fn run(
                &mut self,
                _: &[String],
                _: &[u8],
                stdout: &mut dyn Output,
                stderr: &mut dyn Output,
            ) -> Result<i32, CommandError> {
                let _ = stdout.write(&vec![0; MAX_STREAM_BYTES + 1]);
                let replacement = &mut *stderr;
                let _ = replacement.write(b"looks fine");
                let _ = stdout.write(b"ignored again");
                Ok(0)
            }
        }
        assert_eq!(
            execute(&parse("x | x").unwrap(), b"", &mut Adversary),
            Err(ExecuteError::OutputLimit { stage: 0 })
        );
    }
    #[test]
    fn pipeline_preserves_bytes_status_and_stderr() {
        let r = execute(
            &parse("copy | suffix !").unwrap(),
            b"\0hi",
            &mut TestCommands::default(),
        )
        .unwrap();
        assert_eq!(r.stdout, b"\0hi!");
        assert_eq!(r.stderr, b"e");
        assert_eq!(r.statuses, [1, 0]);
    }
    #[test]
    fn validates_before_dispatch() {
        let mut c = TestCommands::default();
        assert_eq!(
            execute(&parse("copy | copy > x").unwrap(), b"", &mut c),
            Err(ExecuteError::UnsupportedRedirection)
        );
        assert_eq!(
            execute(&Pipeline { commands: vec![] }, b"", &mut c),
            Err(ExecuteError::InvalidPipeline)
        );
        assert_eq!(
            execute(
                &Pipeline {
                    commands: vec![Command {
                        words: vec![],
                        redirections: vec![]
                    }]
                },
                b"",
                &mut c
            ),
            Err(ExecuteError::InvalidPipeline)
        );
        assert_eq!(
            execute(
                &parse("copy").unwrap(),
                &vec![0; MAX_STREAM_BYTES + 1],
                &mut c
            ),
            Err(ExecuteError::LimitExceeded)
        );
        assert_eq!(
            execute(
                &Pipeline {
                    commands: vec![parse("copy").unwrap().commands[0].clone(); MAX_STAGES + 1]
                },
                b"",
                &mut c
            ),
            Err(ExecuteError::LimitExceeded)
        );
        assert_eq!(c.calls, 0);
    }
    #[test]
    fn failures_and_sticky_limits_stop_pipeline() {
        let mut c = TestCommands::default();
        assert_eq!(
            execute(&parse("copy | missing | copy").unwrap(), b"", &mut c),
            Err(ExecuteError::CommandFailed { stage: 1 })
        );
        assert_eq!(c.calls, 2);
        assert_eq!(
            execute(&parse("overflow").unwrap(), b"", &mut c),
            Err(ExecuteError::OutputLimit { stage: 0 })
        );
        assert_eq!(
            execute(&parse("copy | err-overflow").unwrap(), b"", &mut c),
            Err(ExecuteError::OutputLimit { stage: 1 })
        );
        let mut output = Buffer::default();
        assert!(output.write(&vec![0; MAX_STREAM_BYTES]).is_ok());
        assert!(output.write(b"x").is_err());
        assert!(output.write(b"").is_err());
    }
}
