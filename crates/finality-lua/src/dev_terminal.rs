//! Opt-in developer terminal; volatile namespaces, no host I/O or script execution.
use finality_shell::execute::{self, CommandError, Commands, Output};
use finality_vfs::Filesystem;
use std::collections::HashMap;

const MAX_SESSIONS: usize = 32;

#[derive(Default)]
pub(crate) struct Sessions(HashMap<String, Filesystem>);
impl Sessions {
    pub fn remove(&mut self, uuid: &str) {
        self.0.remove(uuid);
    }
    pub fn run(&mut self, uuid: &str, source: &str) -> String {
        let pipeline = match finality_shell::parse(source) {
            Ok(p) => p,
            Err(e) => return format!("parse error: {e}"),
        };
        if !self.0.contains_key(uuid) && self.0.len() >= MAX_SESSIONS {
            return "terminal session limit reached".into();
        }
        let fs = self.0.entry(uuid.to_owned()).or_default();
        match execute::execute(&pipeline, b"", &mut Builtins(fs)) {
            Ok(result) => {
                let mut text = String::from_utf8_lossy(&result.stdout).into_owned();
                text.push_str(&String::from_utf8_lossy(&result.stderr));
                text
            }
            Err(e) => format!("shell error: {e:?}"),
        }
    }
}
struct Builtins<'a>(&'a mut Filesystem);
impl Commands for Builtins<'_> {
    fn run(
        &mut self,
        words: &[String],
        input: &[u8],
        out: &mut dyn Output,
        err: &mut dyn Output,
    ) -> Result<i32, CommandError> {
        let args = &words[1..];
        let result: Result<Vec<u8>, String> = match (words[0].as_str(), args) {
            ("help", []) => {
                Ok(b"help echo cat ls write rm (absolute virtual paths only; volatile)\n".to_vec())
            }
            ("echo", args) => Ok(format!("{}\n", args.join(" ")).into_bytes()),
            ("cat", []) => Ok(input.to_vec()),
            ("cat", [path]) => self
                .0
                .read(path)
                .map(<[u8]>::to_vec)
                .map_err(|e| format!("cat: {e:?}\n")),
            ("ls", []) => self
                .0
                .list("/")
                .map(|v| format!("{}\n", v.join("\n")).into_bytes())
                .map_err(|e| format!("ls: {e:?}\n")),
            ("ls", [path]) => self
                .0
                .list(path)
                .map(|v| format!("{}\n", v.join("\n")).into_bytes())
                .map_err(|e| format!("ls: {e:?}\n")),
            ("write", [path]) => self
                .0
                .write(path, input)
                .map(|()| Vec::new())
                .map_err(|e| format!("write: {e:?}\n")),
            ("rm", [path]) => self
                .0
                .remove(path)
                .map(|()| Vec::new())
                .map_err(|e| format!("rm: {e:?}\n")),
            _ => Err("unknown command or arguments\n".into()),
        };
        match result {
            Ok(bytes) => {
                out.write(&bytes).map_err(|_| CommandError)?;
                Ok(0)
            }
            Err(message) => {
                err.write(message.as_bytes()).map_err(|_| CommandError)?;
                Ok(1)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn isolated_volatile_and_bounded() {
        let mut s = Sessions::default();
        assert_eq!(s.run("a", "echo secret | write /x"), "");
        assert_eq!(s.run("a", "cat /x"), "secret\n");
        assert!(s.run("b", "cat /x").contains("NotFound"));
        assert!(s.run("a", "cat /../x").contains("InvalidPath"));
        assert!(s.run("a", "echo x > /x").contains("UnsupportedRedirection"));
        assert_eq!(s.run("a", "cat /x"), "secret\n");
        s.remove("a");
        assert!(s.run("a", "cat /x").contains("NotFound"));
        assert!(Sessions::default().run("a", "cat /x").contains("NotFound"));
        assert!(s.run("a", &"x".repeat(9000)).contains("parse error"));
    }
}
