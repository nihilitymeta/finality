//! The external commands, run by the host against the virtual filesystem only. Small stand-ins
//! with the common options, not complete implementations.
use crate::Kernel;
use finality_vfs::{Error, Filesystem};

const NAMES: [&str; 17] = [
    "cat", "cp", "grep", "head", "ls", "mkdir", "mv", "rm", "rmdir", "seq", "sh", "sort", "tail",
    "tee", "touch", "uniq", "wc",
];
const MAX_INPUT: usize = 64 * 1024;

pub fn exists(name: &str) -> bool {
    NAMES.contains(&name)
}
pub fn list(fs: &Filesystem, path: &str) -> Option<Vec<String>> {
    if path == "/bin" {
        return Some(NAMES.map(String::from).to_vec());
    }
    fs.list(path).ok()
}
fn reason(e: Error) -> &'static str {
    match e {
        Error::NotFound => "No such file or directory",
        Error::IsDirectory => "Is a directory",
        Error::NotDirectory => "Not a directory",
        Error::LimitExceeded => "Disk or file size limit reached",
        Error::Exists => "File exists",
        Error::NotEmpty => "Directory not empty",
        _ => "Invalid path",
    }
}
fn is_dir(fs: &Filesystem, path: &str) -> bool {
    fs.read(path) == Err(Error::IsDirectory)
}

pub struct Tool {
    name: String,
    cwd: String,
    flags: String,
    args: Vec<String>,
    count: usize,
    input: Vec<u8>,
    ended: bool,
    out: Vec<u8>,
    err: Vec<u8>,
    status: i32,
}
impl Tool {
    pub fn new(argv: Vec<Vec<u8>>, cwd: &str) -> Self {
        let mut argv = argv
            .iter()
            .map(|a| String::from_utf8_lossy(a).into_owned())
            .collect::<Vec<_>>()
            .into_iter();
        let mut tool = Self {
            name: argv.next().unwrap_or_default(),
            cwd: cwd.into(),
            flags: String::new(),
            args: Vec::new(),
            count: 10,
            input: Vec::new(),
            ended: false,
            out: Vec::new(),
            err: Vec::new(),
            status: 0,
        };
        let counts = matches!(tool.name.as_str(), "head" | "tail");
        let mut options = true;
        while let Some(arg) = argv.next() {
            match arg.strip_prefix('-').filter(|a| options && !a.is_empty()) {
                Some("-") => options = false,
                Some(flags) if counts => {
                    let digits = flags.trim_start_matches('n');
                    let next = if digits.is_empty() {
                        argv.next().unwrap_or_default()
                    } else {
                        digits.to_owned()
                    };
                    match next.parse() {
                        Ok(n) => tool.count = n,
                        Err(_) => tool.fail(&format!("bad count '{next}'")),
                    }
                }
                Some(flags) => tool.flags.push_str(flags),
                None => tool.args.push(arg),
            }
        }
        tool
    }
    fn flag(&self, f: char) -> bool {
        self.flags.contains(f)
    }
    fn resolve(&self, path: &str) -> String {
        let mut parts = Vec::new();
        let base = if path.starts_with('/') { "" } else { &self.cwd };
        for part in base.split('/').chain(path.split('/')) {
            match part {
                "" | "." => {}
                ".." => drop(parts.pop()),
                _ => parts.push(part),
            }
        }
        format!("/{}", parts.join("/"))
    }
    fn fail(&mut self, why: &str) {
        self.err.extend(format!("{}: {why}\n", self.name).bytes());
        self.status = 1 << 8;
    }
    fn check(&mut self, path: &str, result: Result<(), Error>) {
        if let Err(e) = result {
            self.fail(&format!("{path}: {}", reason(e)));
        }
    }
    fn reads_input(&self) -> bool {
        matches!(
            self.name.as_str(),
            "cat" | "grep" | "head" | "sort" | "tail" | "tee" | "uniq" | "wc"
        )
    }
    /// Files to read: all arguments but grep's pattern. `tee` only writes its files.
    fn sources(&self) -> &[String] {
        match self.name.as_str() {
            "tee" => &[],
            "grep" => self.args.get(1..).unwrap_or(&[]),
            _ => &self.args,
        }
    }
    /// Move as much data as possible: whether anything moved, and the status once finished.
    pub(crate) fn step(&mut self, k: &mut Kernel, pid: i32) -> (bool, Option<i32>) {
        let mut moved = false;
        if !self.ended {
            if self.reads_input() && self.sources().is_empty() {
                let max = (MAX_INPUT - self.input.len()).max(1);
                match k.read(pid, 0, max, &mut self.input) {
                    None => return (false, None),
                    Some(n) if n > 0 && self.input.len() < MAX_INPUT => {
                        // `cat` passes data on as it comes, `head` stops early.
                        if self.name == "cat" {
                            self.out.append(&mut self.input);
                        } else if self.name != "head" || lines(&self.input).count() <= self.count {
                            return (true, None);
                        } else {
                            self.ended = true;
                        }
                    }
                    Some(n) => {
                        self.ended = true;
                        if n > 0 && self.name != "head" {
                            self.fail("input too long");
                        }
                    }
                }
            } else {
                self.ended = true;
                if self.reads_input() {
                    for path in self.sources().to_vec() {
                        match k.fs.read(&self.resolve(&path)) {
                            Ok(data) => self.input.extend_from_slice(data),
                            Err(e) => self.check(&path, Err(e)),
                        }
                    }
                }
            }
            moved = true;
            if self.ended {
                self.finish(&mut k.fs);
            }
        }
        for (fd, err) in [(2, true), (1, false)] {
            let buf = if err { &mut self.err } else { &mut self.out };
            while !buf.is_empty() {
                match k.write(pid, fd, buf) {
                    None => return (moved, None),
                    Some(n) if n > 0 => drop(buf.drain(..n as usize)),
                    Some(-64) => return (true, Some(13)), // SIGPIPE
                    Some(_) => return (true, Some(1 << 8)),
                }
                moved = true;
            }
        }
        (moved, self.ended.then_some(self.status))
    }
    fn finish(&mut self, fs: &mut Filesystem) {
        let input = std::mem::take(&mut self.input);
        let args = self.args.clone();
        match self.name.as_str() {
            "cat" => self.out.extend(input),
            "head" => self.out.extend(lines(&input).take(self.count).flatten()),
            "tail" => {
                let skip = lines(&input).count().saturating_sub(self.count);
                self.out.extend(lines(&input).skip(skip).flatten());
            }
            "sort" => {
                let mut all: Vec<_> = lines(&input).map(<[u8]>::to_vec).collect();
                if let Some(last) = all.last_mut().filter(|l| !l.ends_with(b"\n")) {
                    last.push(b'\n');
                }
                if self.flag('n') {
                    all.sort_by_key(|l| {
                        let text = String::from_utf8_lossy(l);
                        text.trim().parse::<i64>().unwrap_or(0)
                    });
                } else {
                    all.sort();
                }
                if self.flag('r') {
                    all.reverse();
                }
                if self.flag('u') {
                    all.dedup();
                }
                self.out.extend(all.concat());
            }
            "uniq" => {
                let mut all: Vec<_> = lines(&input).collect();
                all.dedup();
                self.out.extend(all.concat());
            }
            "wc" => {
                let text = String::from_utf8_lossy(&input);
                let counts = [
                    ('l', input.iter().filter(|&&b| b == b'\n').count()),
                    ('w', text.split_whitespace().count()),
                    ('c', input.len()),
                ];
                let any = counts.iter().any(|(f, _)| self.flag(*f));
                let shown: Vec<_> = counts
                    .iter()
                    .filter(|(f, _)| !any || self.flag(*f))
                    .map(|(_, n)| n.to_string())
                    .collect();
                self.out.extend(format!("{}\n", shown.join(" ")).bytes());
            }
            "grep" => {
                let Some(word) = args.first() else {
                    return self.fail("no text to look for");
                };
                let fold = |s: &str| {
                    if self.flag('i') {
                        s.to_lowercase()
                    } else {
                        s.into()
                    }
                };
                let word = fold(word);
                let found: Vec<_> = lines(&input)
                    .filter(|l| fold(&String::from_utf8_lossy(l)).contains(&word) != self.flag('v'))
                    .collect();
                if self.status == 0 {
                    self.status = i32::from(found.is_empty()) << 8;
                }
                if !self.flag('q') {
                    self.out.extend(found.concat());
                }
            }
            "seq" => {
                let n: Result<Vec<i64>, _> = args.iter().map(|a| a.parse()).collect();
                let (from, to) = match n.as_deref() {
                    Ok([to]) => (1, *to),
                    Ok([from, to]) => (*from, *to),
                    _ => return self.fail("usage: seq [first] last"),
                };
                let numbers = (from..=to).take(10_000);
                self.out
                    .extend(numbers.flat_map(|i| format!("{i}\n").into_bytes()));
            }
            "ls" => {
                let paths = if args.is_empty() {
                    vec![".".to_owned()]
                } else {
                    args
                };
                for path in &paths {
                    let full = self.resolve(path);
                    match list(fs, &full) {
                        Some(names) => {
                            if paths.len() > 1 {
                                self.out.extend(format!("{path}:\n").bytes());
                            }
                            for name in names {
                                let dir =
                                    is_dir(fs, &format!("{}/{name}", full.trim_end_matches('/')));
                                let mark = if dir { "/" } else { "" };
                                self.out.extend(format!("{name}{mark}\n").bytes());
                            }
                        }
                        None => match fs.read(&full) {
                            Ok(_) => self.out.extend(format!("{path}\n").bytes()),
                            Err(e) => self.check(path, Err(e)),
                        },
                    }
                }
            }
            "tee" => {
                for path in &args {
                    let full = self.resolve(path);
                    let result = parent_exists(fs, &full).and_then(|()| fs.write(&full, &input));
                    self.check(path, result);
                }
                self.out.extend(input);
            }
            "touch" => {
                for path in &args {
                    let full = self.resolve(path);
                    if fs.read(&full) == Err(Error::NotFound) {
                        let result = parent_exists(fs, &full).and_then(|()| fs.write(&full, b""));
                        self.check(path, result);
                    }
                }
            }
            "mkdir" => {
                for path in &args {
                    let full = self.resolve(path);
                    if self.flag('p') {
                        let ends = full.match_indices('/').skip(1).map(|(i, _)| i);
                        for end in ends.chain([full.len()]) {
                            let result = match fs.mkdir(&full[..end]) {
                                Err(Error::Exists) if is_dir(fs, &full[..end]) => Ok(()),
                                other => other,
                            };
                            self.check(path, result);
                        }
                    } else {
                        let result = fs.mkdir(&full);
                        self.check(path, result);
                    }
                }
            }
            "rmdir" => {
                for path in &args {
                    let result = fs.rmdir(&self.resolve(path));
                    self.check(path, result);
                }
            }
            "rm" => {
                for path in &args {
                    let full = self.resolve(path);
                    let result = match fs.remove(&full) {
                        Err(Error::NotFound) if self.flag('f') => Ok(()),
                        Err(Error::IsDirectory) if self.flag('r') && full != "/" => {
                            remove_tree(fs, &full)
                        }
                        other => other,
                    };
                    self.check(path, result);
                }
            }
            "cp" | "mv" => {
                let Some((to, from)) = args.split_last().filter(|(_, from)| !from.is_empty())
                else {
                    return self.fail("usage: from... to");
                };
                let target = self.resolve(to);
                let into = is_dir(fs, &target);
                if from.len() > 1 && !into {
                    return self.fail(&format!("{to}: Not a directory"));
                }
                for path in from {
                    let full = self.resolve(path);
                    let to = match full.rsplit('/').next() {
                        Some(name) if into => format!("{}/{name}", target.trim_end_matches('/')),
                        _ => target.clone(),
                    };
                    let result = copy(fs, &full, &to, self.name == "mv" || self.flag('r'))
                        .and_then(|()| match self.name.as_str() {
                            "mv" if is_dir(fs, &full) => remove_tree(fs, &full),
                            "mv" => fs.remove(&full),
                            _ => Ok(()),
                        });
                    self.check(path, result);
                }
            }
            _ => self.status = 127 << 8,
        }
    }
}
fn parent_exists(fs: &Filesystem, path: &str) -> Result<(), Error> {
    let parent = &path[..path.rfind('/').unwrap_or(0)];
    match fs.list(if parent.is_empty() { "/" } else { parent }) {
        Ok(_) => Ok(()),
        Err(e) => Err(e),
    }
}
/// Every path below `dir`, children before their parents.
fn tree(fs: &Filesystem, dir: &str) -> Vec<String> {
    let mut out = Vec::new();
    for name in fs.list(dir).unwrap_or_default() {
        let path = format!("{dir}/{name}");
        out.extend(tree(fs, &path));
        out.push(path);
    }
    out
}
fn remove_tree(fs: &mut Filesystem, dir: &str) -> Result<(), Error> {
    for path in tree(fs, dir).into_iter().chain([dir.to_owned()]) {
        match if is_dir(fs, &path) {
            fs.rmdir(&path)
        } else {
            fs.remove(&path)
        } {
            // A directory that existed only through its files.
            Ok(()) | Err(Error::NotFound) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}
/// All or nothing.
fn copy(fs: &mut Filesystem, from: &str, to: &str, recursive: bool) -> Result<(), Error> {
    if from == to || to.strip_prefix(from).is_some_and(|t| t.starts_with('/')) {
        return Err(Error::InvalidPath);
    }
    parent_exists(fs, to)?;
    if !is_dir(fs, from) {
        let data = fs.read(from)?.to_vec();
        return fs.write(to, &data);
    }
    if !recursive {
        return Err(Error::IsDirectory);
    }
    let mut next = fs.clone();
    next.mkdir(to)?;
    for path in tree(fs, from).iter().rev() {
        let target = format!("{to}{}", &path[from.len()..]);
        match fs.read(path) {
            Ok(data) => next.write(&target, data)?,
            Err(_) => match next.mkdir(&target) {
                Ok(()) | Err(Error::Exists) => {}
                Err(e) => return Err(e),
            },
        }
    }
    *fs = next;
    Ok(())
}
fn lines(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    data.split_inclusive(|&b| b == b'\n')
}
