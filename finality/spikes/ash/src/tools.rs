//! The few external commands of the spike, run by the host against the virtual filesystem only.
use crate::Kernel;
use finality_vfs::Filesystem;

const NAMES: [&str; 9] = ["cat", "grep", "head", "ls", "rm", "seq", "sh", "sort", "wc"];
pub fn exists(name: &str) -> bool {
    NAMES.contains(&name)
}
pub fn list(fs: &Filesystem, path: &str) -> Option<Vec<String>> {
    if path == "/bin" {
        return Some(NAMES.map(String::from).to_vec());
    }
    fs.list(path).ok()
}

pub struct Tool {
    argv: Vec<String>,
    cwd: String,
    input: Vec<u8>,
    ended: bool,
    out: Vec<u8>,
    err: Vec<u8>,
    status: i32,
}
impl Tool {
    pub fn new(argv: Vec<Vec<u8>>, cwd: &str) -> Self {
        let argv = argv
            .iter()
            .map(|a| String::from_utf8_lossy(a).into_owned())
            .collect();
        Self {
            argv,
            cwd: cwd.into(),
            input: Vec::new(),
            ended: false,
            out: Vec::new(),
            err: Vec::new(),
            status: 0,
        }
    }
    fn resolve(&self, path: &str) -> String {
        let mut parts = Vec::new();
        for part in [if path.starts_with('/') { "" } else { &self.cwd }, path]
            .iter()
            .flat_map(|p| p.split('/'))
        {
            match part {
                "" | "." => {}
                ".." => drop(parts.pop()),
                _ => parts.push(part),
            }
        }
        format!("/{}", parts.join("/"))
    }
    fn file(&mut self, k: &Kernel, path: &str) {
        match k.fs.read(&self.resolve(path)) {
            Ok(data) => self.input.extend_from_slice(data),
            Err(e) => self.fail(&format!("{path}: {e:?}")),
        }
    }
    fn fail(&mut self, why: &str) {
        self.err
            .extend(format!("{}: {why}\n", self.argv[0]).bytes());
        self.status = 1 << 8;
    }
    /// Move as much data as possible: whether anything moved, and the status once finished.
    pub(crate) fn step(&mut self, k: &mut Kernel, pid: i32) -> (bool, Option<i32>) {
        let mut moved = false;
        if !self.ended {
            let args: Vec<String> = self.argv[1..]
                .iter()
                .enumerate()
                .filter(|(i, a)| !a.starts_with('-') && self.argv[*i] != "-n")
                .map(|(_, a)| a.clone())
                .collect();
            let skip = usize::from(self.argv[0] == "grep");
            let files = args.get(skip..).unwrap_or(&[]).to_vec();
            let reads = !matches!(self.argv[0].as_str(), "ls" | "rm" | "seq");
            if reads && files.is_empty() {
                let limit = 64 * 1024;
                match k.read(
                    pid,
                    0,
                    limit - self.input.len().min(limit - 1),
                    &mut self.input,
                ) {
                    None => return (false, None),
                    Some(n) if n > 0 && self.input.len() < limit => {
                        // `cat` passes data on as it comes, `head` stops early.
                        if self.argv[0] == "cat" {
                            self.out.append(&mut self.input);
                        } else if self.argv[0] != "head"
                            || lines(&self.input).count() <= self.count()
                        {
                            return (true, None);
                        } else {
                            self.ended = true;
                        }
                    }
                    Some(_) => self.ended = true,
                }
                moved = true;
            } else {
                self.ended = true;
                if reads {
                    for f in &files {
                        self.file(k, f);
                    }
                }
            }
            if self.ended {
                self.finish(k, &args);
            }
        }
        for (fd, err) in [(2, true), (1, false)] {
            let buf = if err { &mut self.err } else { &mut self.out };
            while !buf.is_empty() {
                match k.write(pid, fd, buf) {
                    None => return (moved, None),
                    Some(n) if n > 0 => drop(buf.drain(..n as usize)),
                    Some(_) => return (true, Some(13)),
                }
                moved = true;
            }
        }
        (moved, self.ended.then_some(self.status))
    }
    fn count(&self) -> usize {
        self.argv
            .windows(2)
            .find_map(|w| {
                if w[0] == "-n" {
                    w[1].parse()
                } else {
                    w[1].strip_prefix('-')?.trim_start_matches('n').parse()
                }
                .ok()
            })
            .unwrap_or(10)
    }
    fn finish(&mut self, k: &mut Kernel, args: &[String]) {
        let input = std::mem::take(&mut self.input);
        match self.argv[0].as_str() {
            "cat" => self.out.extend(input),
            "head" => self.out.extend(lines(&input).take(self.count()).flatten()),
            "sort" => {
                let mut all: Vec<_> = lines(&input).collect();
                all.sort();
                self.out.extend(all.concat());
            }
            "wc" => self
                .out
                .extend(format!("{}\n", lines(&input).count()).bytes()),
            "grep" => {
                let word = args.first().cloned().unwrap_or_default();
                for line in lines(&input).filter(|l| String::from_utf8_lossy(l).contains(&word)) {
                    self.out.extend(line);
                }
                self.status = i32::from(self.out.is_empty()) << 8;
            }
            "seq" => {
                let n: u32 = args
                    .first()
                    .and_then(|a| a.parse().ok())
                    .unwrap_or(0)
                    .min(10_000);
                self.out
                    .extend((1..=n).flat_map(|i| format!("{i}\n").into_bytes()));
            }
            "ls" => {
                let path = self.resolve(args.first().map_or("", String::as_str));
                match list(&k.fs, &path) {
                    Some(names) => self
                        .out
                        .extend(names.iter().flat_map(|n| format!("{n}\n").into_bytes())),
                    None => self.fail(&format!("{path}: not a directory")),
                }
            }
            "rm" => {
                for path in args {
                    if let Err(e) = k.fs.remove(&self.resolve(path)) {
                        self.fail(&format!("{path}: {e:?}"));
                    }
                }
            }
            _ => self.status = 127 << 8,
        }
    }
}
fn lines(data: &[u8]) -> impl Iterator<Item = Vec<u8>> + '_ {
    data.split_inclusive(|&b| b == b'\n').map(<[u8]>::to_vec)
}
