//! Bounded shell-like syntax and capability-injected execution.
//! See `finality/docs/shell-syntax.md`.

pub mod execute;

use std::fmt;

pub const MAX_INPUT_BYTES: usize = 8192;
pub const MAX_TOKENS: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pipeline {
    pub commands: Vec<Command>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    /// Literal words, with quote delimiters removed. The first word is the command name.
    pub words: Vec<String>,
    /// Redirections in source order. Targets are literal words, not host paths.
    pub redirections: Vec<Redirection>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Redirection {
    pub kind: RedirectionKind,
    pub target: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedirectionKind {
    Input,
    Output,
    Append,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    /// Byte offset in the original UTF-8 input (or its length at end of input).
    pub offset: usize,
    pub message: &'static str,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} at byte {}", self.message, self.offset)
    }
}
impl std::error::Error for ParseError {}

#[derive(Debug, PartialEq, Eq)]
enum Kind {
    Word(String),
    Pipe,
    Redirect(RedirectionKind),
}
#[derive(Debug)]
struct Token {
    offset: usize,
    kind: Kind,
}

fn error(offset: usize, message: &'static str) -> ParseError {
    ParseError { offset, message }
}

/// Parse one pipeline. This function performs no expansion, I/O, or execution.
pub fn parse(input: &str) -> Result<Pipeline, ParseError> {
    if input.len() > MAX_INPUT_BYTES {
        return Err(error(MAX_INPUT_BYTES, "input too long"));
    }
    let tokens = lex(input)?;
    let mut commands = Vec::new();
    let mut words = Vec::new();
    let mut redirections = Vec::new();
    let mut tokens = tokens.into_iter();
    while let Some(token) = tokens.next() {
        match token.kind {
            Kind::Word(word) => words.push(word),
            Kind::Redirect(kind) => match tokens.next() {
                Some(Token {
                    kind: Kind::Word(target),
                    ..
                }) => {
                    redirections.push(Redirection { kind, target });
                }
                Some(next) => return Err(error(next.offset, "expected redirection target")),
                None => return Err(error(input.len(), "expected redirection target")),
            },
            Kind::Pipe => {
                if words.is_empty() {
                    return Err(error(token.offset, "expected command"));
                }
                commands.push(Command {
                    words: std::mem::take(&mut words),
                    redirections: std::mem::take(&mut redirections),
                });
            }
        }
    }
    if words.is_empty() {
        return Err(error(input.len(), "expected command"));
    }
    commands.push(Command {
        words,
        redirections,
    });
    Ok(Pipeline { commands })
}

fn lex(input: &str) -> Result<Vec<Token>, ParseError> {
    let mut chars = input.char_indices().peekable();
    let mut tokens = Vec::new();
    while let Some(&(offset, c)) = chars.peek() {
        if c == ' ' || c == '\t' {
            chars.next();
            continue;
        }
        if tokens.len() == MAX_TOKENS {
            return Err(error(offset, "too many tokens"));
        }
        let kind = match c {
            '|' => {
                chars.next();
                Kind::Pipe
            }
            '<' | '>' => {
                chars.next();
                if c == '>' && chars.peek().is_some_and(|&(_, next)| next == '>') {
                    chars.next();
                    Kind::Redirect(RedirectionKind::Append)
                } else {
                    Kind::Redirect(if c == '<' {
                        RedirectionKind::Input
                    } else {
                        RedirectionKind::Output
                    })
                }
            }
            _ => {
                let mut word = String::new();
                let mut unquoted_unescaped = true;
                while let Some(&(pos, ch)) = chars.peek() {
                    match ch {
                        ' ' | '\t' | '|' | '<' | '>' => break,
                        '\'' | '"' => {
                            unquoted_unescaped = false;
                            chars.next();
                            let quote = ch;
                            let mut closed = false;
                            while let Some((qpos, qc)) = chars.next() {
                                if qc == quote {
                                    closed = true;
                                    break;
                                }
                                if qc.is_control() {
                                    return Err(error(qpos, "control character is not supported"));
                                }
                                if quote == '"' && (qc == '$' || qc == '`' || qc == '\\') {
                                    return Err(error(qpos, "unsupported double-quoted syntax"));
                                }
                                word.push(qc);
                            }
                            if !closed {
                                return Err(error(pos, "unterminated quote"));
                            }
                        }
                        '\\' => {
                            unquoted_unescaped = false;
                            chars.next();
                            let Some((escaped_pos, escaped)) = chars.next() else {
                                return Err(error(pos, "trailing escape"));
                            };
                            if escaped.is_control() {
                                return Err(error(
                                    escaped_pos,
                                    "control character is not supported",
                                ));
                            }
                            word.push(escaped);
                        }
                        '$' | '`' | ';' | '&' | '(' | ')' | '{' | '}' | '*' | '?' | '[' | ']'
                        | '#' | '~' => return Err(error(pos, "unsupported shell syntax")),
                        ch if ch.is_control() => {
                            return Err(error(pos, "control character is not supported"));
                        }
                        _ => {
                            chars.next();
                            word.push(ch);
                        }
                    }
                }
                // Reject shell file-descriptor prefixes instead of silently treating them as arguments.
                if unquoted_unescaped
                    && word.chars().all(|c| c.is_ascii_digit())
                    && !word.is_empty()
                    && matches!(chars.peek(), Some((_, '<' | '>')))
                {
                    return Err(error(
                        offset,
                        "file descriptor redirection is not supported",
                    ));
                }
                Kind::Word(word)
            }
        };
        tokens.push(Token { offset, kind });
    }
    Ok(tokens)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pipeline_quotes_and_redirections() {
        let p = parse(r#"cat < 'in file' | echo pre" two"'' \> >>out"#).unwrap();
        assert_eq!(p.commands.len(), 2);
        assert_eq!(p.commands[0].words, ["cat"]);
        assert_eq!(
            p.commands[0].redirections,
            [Redirection {
                kind: RedirectionKind::Input,
                target: "in file".into()
            }]
        );
        assert_eq!(p.commands[1].words, ["echo", "pre two", ">"]);
        assert_eq!(p.commands[1].redirections[0].kind, RedirectionKind::Append);
    }

    #[test]
    fn rejects_invalid_and_unsupported() {
        for input in [
            "", "| x", "x |", "x || y", "x >", "x > | y", "> file", "x 'oops", "x \\", "x $HOME",
            "x; y", "x 2>f", "x <<f", "x\ny", "x \"$x\"",
        ] {
            assert!(parse(input).is_err(), "accepted {input:?}");
        }
        assert_eq!(parse("é $").unwrap_err().offset, 3);
    }

    #[test]
    fn numeric_fd_detection_respects_quoting_and_escaping() {
        for input in [
            "echo '2'>out",
            "echo \"2\">out",
            r"echo \2>out",
            "echo 2''>out",
        ] {
            let parsed = parse(input).unwrap();
            assert_eq!(parsed.commands[0].words, ["echo", "2"], "{input:?}");
            assert_eq!(parsed.commands[0].redirections.len(), 1);
        }
        assert!(parse("echo 2>out").is_err());
    }

    #[test]
    fn controls_rejected_in_every_word_context() {
        for c in ['\t', '\n', '\r', '\0', '\u{7f}', '\u{85}'] {
            for input in [
                format!("echo '{c}'"),
                format!("echo \"{c}\""),
                format!("echo \\{c}"),
            ] {
                assert!(parse(&input).is_err(), "accepted {input:?}");
            }
            if c != '\t' {
                assert!(parse(&format!("echo a{c}b")).is_err());
            }
        }
        assert_eq!(
            parse("echo\tword").unwrap().commands[0].words,
            ["echo", "word"]
        );
    }

    #[test]
    fn literals_and_limits() {
        assert_eq!(
            parse("'' '$x' \\$x").unwrap().commands[0].words,
            ["", "$x", "$x"]
        );
        assert!(parse(&"a".repeat(MAX_INPUT_BYTES)).is_ok());
        assert!(parse(&"a".repeat(MAX_INPUT_BYTES + 1)).is_err());
        assert!(parse(&vec!["x"; MAX_TOKENS].join(" ")).is_ok());
        assert!(parse(&vec!["x"; MAX_TOKENS + 1].join(" ")).is_err());
    }
}
