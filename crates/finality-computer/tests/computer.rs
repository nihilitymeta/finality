//! These pass without checking anything if `build-programs.sh` has not been run.
use finality_computer::{Computer, Computers, Turn, available, prepare};
use finality_vfs::Filesystem;
use std::time::{Duration, Instant};

const LONG: Duration = Duration::from_secs(20);

struct Session(Computer);
impl Session {
    fn on(disk: Filesystem) -> Self {
        let mut s = Self(Computer::new(&prepare().unwrap(), disk).unwrap());
        assert_eq!(s.settle(), "$ ");
        s
    }
    fn new() -> Self {
        Self::on(Filesystem::new())
    }
    /// Run until the shell waits for a line and nothing else is going on.
    fn settle(&mut self) -> String {
        let (start, mut out) = (Instant::now(), String::new());
        while start.elapsed() < LONG {
            let turn = self.0.run(Duration::from_millis(5));
            out += &self.0.output();
            match turn {
                Turn::Idle(None) => return out,
                Turn::Idle(Some(ms)) => std::thread::sleep(Duration::from_millis(ms.min(20))),
                Turn::Busy => {}
            }
        }
        panic!("still busy: {out}");
    }
    /// Run for a while whatever happens.
    fn for_a_while(&mut self, time: Duration) -> String {
        let (start, mut out) = (Instant::now(), String::new());
        while start.elapsed() < time {
            self.0.run(Duration::from_millis(5));
            out += &self.0.output();
        }
        out
    }
    /// The output of a line, without the prompt.
    fn sh(&mut self, line: &str) -> String {
        assert!(self.0.type_text(&format!("{line}\n")));
        let out = self.settle();
        out.strip_suffix("$ ").map(String::from).unwrap_or(out)
    }
    fn check(&mut self, cases: &[(&str, &str)]) {
        for (line, want) in cases {
            assert_eq!(self.sh(line), *want, "{line}");
        }
    }
}

macro_rules! programs_or_skip {
    () => {
        if !available() {
            return;
        }
    };
}

#[test]
fn shell_language() {
    programs_or_skip!();
    let mut s = Session::new();
    s.check(&[
        ("x=5; echo $((x * 8 + 2))", "42\n"),
        ("echo one > /a; echo two >> /a; cat /a | wc -l", "2\n"),
        ("n=$(cat /a | head -n 1); echo got $n", "got one\n"),
        (
            "f() { echo hi $1; return 3; }; f bob; echo $?",
            "hi bob\n3\n",
        ),
        ("(x=9; echo $x); echo $x", "9\n5\n"),
        (
            "echo 'echo $1; exit 4' > /s.sh; sh /s.sh yo; echo $?",
            "yo\n4\n",
        ),
        ("/s.sh direct", "direct\n"),
        (
            "mkdir /d; echo x > /d/f; cd /d; ls; pwd; cd ..; pwd",
            "f\n/d\n/\n",
        ),
        ("echo /*", "/a /bin /d /s.sh\n"),
        ("set -- a b; echo $# ${2#b}x ${nope:-no}", "2 x no\n"),
        ("nosuch 2>/e; echo $?; wc -l < /e", "127\n1\n"),
        (
            "echo x > nodir/f",
            "sh: 12: cannot create nodir/f: Directory nonexistent\n",
        ),
        (
            "for i in $(seq 100); do : & done; wait; echo x | cat",
            "x\n",
        ),
        ("cat > /typed", ""),
    ]);
    s.0.type_text("by hand\n");
    s.0.end_input();
    s.settle();
    s.check(&[("cat /typed", "by hand\n")]);
    // Ctrl+D at the prompt does not end the shell.
    s.0.end_input();
    assert_eq!(s.settle(), "");
    s.check(&[("echo $x", "5\n")]);
}

#[test]
fn toybox_programs() {
    programs_or_skip!();
    let mut s = Session::new();
    s.check(&[
        (
            "printf '3\\n10\\n2\\n' > n; sort -n n | tail -n 2 | tr '\\n' ' '",
            "3 10 ",
        ),
        ("sed -e 's/1/one/' -e '/2/d' n", "3\none0\n"),
        ("awk '{ s += $1 } END { print s, NR }' n", "15 3\n"),
        ("grep -E '^(3|2)$' n | wc -l", "2\n"),
        ("sed -i 's/3/three/' n; head -n 1 n", "three\n"),
        (
            "mkdir -p a/b; echo z > a/b/c; cp -r a d; mv d/b/c d/x; find d | sort",
            "d\nd/b\nd/x\n",
        ),
        ("rm -r a d; ls | cat", "bin\nn\n"),
        ("seq 3 | xargs echo", "1 2 3\n"),
        ("echo hello | md5sum | cut -c 1-8", "b1946ac9\n"),
        ("echo 'a b' | awk '{ print $2 | \"cat\" }'", "b\n"),
        (
            "expr 6 '*' 7; basename /x/y.z .z; printf '%03d\\n' 7",
            "42\ny\n007\n",
        ),
        ("echo one > p; echo two > q; diff p q | tail -n 1", "+two\n"),
        ("test -f p && [ ! -d p ] && echo yes", "yes\n"),
        ("cat /nope", "cat: /nope: No such file or directory\n"),
        (
            "mkdir /bin/x; touch /bin/y 2>/dev/null; echo $?",
            "mkdir: '/bin/x': Permission denied\n1\n",
        ),
    ]);
}

#[test]
fn luau_scripts() {
    programs_or_skip!();
    let mut s = Session::new();
    s.check(&[
        ("luau -e 'print(6 * 7, \"x\", {1} ~= nil)'", "42\tx\ttrue\n"),
        ("printf '#!/bin/luau\\nlocal a, b = ...\\nprint(a, b)\\nexit(3)\\n' > t.luau", ""),
        ("./t.luau one two; echo $?", "one\ttwo\n3\n"),
        ("echo 'return { double = function(n) return n * 2 end }' > m.luau", ""),
        ("luau -e 'print(require(\"./m\").double(21))'", "42\n"),
        ("luau -e 'fs.mkdir(\"d\") fs.write(\"d/f\", \"a\") fs.append(\"d/f\", \"b\") print(fs.read(\"d/f\"), fs.kind(\"d\"), #fs.list(\"d\"))'", "ab\tdirectory\t1\n"),
        ("luau -e 'local out, code = sh(\"echo hi; exit 5\") write(out, code, \"\\n\")'", "hi\n5\n"),
        ("printf 'a\\nb\\n' | luau -e 'local n = 0 while read() do n += 1 end print(n)'", "2\n"),
        ("luau -e 'print(pcall(function() error(\"no\", 0) end))'", "false\tno\n"),
        ("luau -e 'local co = coroutine.wrap(function() coroutine.yield(1) end) print(co())'", "1\n"),
        ("luau -e 'print(pcall(fs.read, \"/nope\"))'", "false\t/nope: No such file or directory\n"),
        ("luau -e 'print(loadstring(\"return 1 +\"))' | cut -c 1-3", "nil\n"),
        ("seq 3 | luau -e 'while true do local l = read() if not l then break end print(l * l) end' | tail -n 1", "9\n"),
    ]);
    let error = s.sh("echo 'local x = = 1' > bad.luau; luau bad.luau; echo $?");
    assert!(
        error.starts_with("bad.luau:1:") && error.ends_with("1\n"),
        "{error}"
    );
    let error = s.sh("printf '\\nerror(\"oops\")\\n' > e.luau; luau e.luau");
    assert!(error.starts_with("e.luau:2: oops\n"), "{error}");
    // Interactive.
    s.0.type_text("luau\n1 + 1\nx = 4\nprint(x)\n");
    let out = s.settle();
    assert_eq!(out, "> 2\n> > 4\n> ");
    s.0.end_input();
    s.settle();
    s.check(&[("echo back", "back\n")]);
}

#[test]
fn ctrl_c_and_background_jobs() {
    programs_or_skip!();
    let mut s = Session::new();
    s.sh("x=7");
    let brief = Duration::from_millis(60);
    for line in [
        "cat",
        "cat | sort",
        "((((",
        "echo 'open",
        "read y",
        "while :; do :; done",
        "while :; do echo spam; done",
        "luau -e 'while true do end'",
        "luau -e 'while true do pcall(function() while true do end end) end'",
        "yes | awk '{ n++ }'",
        "sleep 1000",
        "x=7; while :; do sh -c 'while :; do :; done'; done",
    ] {
        s.0.type_text(&format!("{line}\n"));
        s.for_a_while(brief);
        s.0.interrupt();
        let out = s.settle();
        assert!(
            out.ends_with("$ ") && !out.contains("restarted"),
            "{line}: {out:?}"
        );
        assert_eq!(s.sh("echo $x"), "7\n", "{line}");
        assert!(s.0.at_rest(), "{line}");
    }
    s.0.type_text("trap 'echo caught' INT; cat\n");
    s.for_a_while(brief);
    s.0.interrupt();
    assert!(s.settle().contains("caught"));

    // A background job goes on through Ctrl+C, and the shell stays usable meanwhile.
    let mut s = Session::new();
    s.0.type_text(
        "luau -e 'local n = 0 while true do n += 1 fs.write(\"/n\", `{n}`) sleep(0.01) end' &\n",
    );
    s.for_a_while(Duration::from_millis(200));
    s.0.interrupt();
    s.for_a_while(Duration::from_millis(100));
    assert!(!s.0.at_rest());
    s.0.type_text("cat /n; kill $!; wait; cat /n; echo ended\n");
    let out = s.settle();
    assert!(out.contains("ended") && s.0.at_rest(), "{out}");
}

/// Whatever is typed, the computer must stay controllable and keep its files.
#[test]
fn hostile_programs_are_contained() {
    programs_or_skip!();
    for attack in [
        "f() { f; }; f",
        "f() { f | f & }; f",
        "while :; do sh -c 'while :; do :; done' & done",
        "x=a; while :; do x=$x$x; done",
        "while :; do echo x >> /big; done",
        "i=0; while :; do i=$((i+1)); echo x > /f$i; done",
        "while :; do sleep 1000 & done",
        "yes > /big",
        "yes | sort",
        "luau -e 'local t = {} while true do t[#t + 1] = string.rep(\"x\", 1000) .. #t end'",
        "luau -e 'local function f() return f() + 1 end f()'",
        "luau -e 'string.rep(\"x\", 1e9)'",
        "luau -e 'local s = string.rep(\"a\", 30) print(string.find(s, string.rep(\"a?\", 30) .. s))'",
        "luau -e 'local f = function(f) return pcall(f, f) end f(f)'",
        "luau -e 'while true do sh(\"luau -e 1 &\") end'",
        "luau -e 'local t = setmetatable({}, {__index = function(t, k) return t[k] end}) print(t.x)'",
        "awk 'BEGIN { while (1) s = s \"xxxxxxxxxxxxxxxx\" }'",
        "trap '' INT; while :; do :; done",
        "kill -9 $$",
        "exec luau -e 'while true do end'",
        "exit",
        "exec 0</dev/null",
        "rm -rf /",
    ] {
        let mut s = Session::new();
        s.sh("mkdir -p /keep/this; echo safe > /keep/this/file");
        s.0.type_text(&format!("{attack}\n"));
        let start = Instant::now();
        s.for_a_while(Duration::from_millis(250));
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "{attack}: a turn took too long"
        );
        let (processes, memory) = s.0.usage();
        assert!(
            processes <= 24 && memory <= 32 << 20,
            "{attack}: {processes} {memory}"
        );
        s.0.interrupt();
        s.for_a_while(Duration::from_millis(1500));
        s.0.interrupt();
        s.for_a_while(Duration::from_millis(100));
        s.0.type_text("\nkill -9 -1; echo ok; cat /keep/this/file\n");
        let out = s.for_a_while(Duration::from_millis(300));
        assert!(out.contains("ok\n"), "{attack}: {out:?}");
        assert!(
            out.contains("safe\n") || attack.starts_with("rm"),
            "{attack}: {out:?}"
        );
    }
}

#[test]
fn only_the_virtual_disk_is_reachable() {
    programs_or_skip!();
    let secret = std::env::temp_dir().join("finality-computer-secret");
    std::fs::write(&secret, "secret").unwrap();
    let path = secret.display();
    let mut s = Session::new();
    for line in [
        "cat /etc/passwd",
        "cat ../../../../etc/passwd",
        &format!("cat {path}"),
        "ls /home",
        "/usr/bin/id",
        "luau -e 'print(fs.read(\"/etc/passwd\"))'",
        "luau -e 'print(fs.read(\"/bin/../../etc/passwd\"))'",
        "awk '{ print }' /proc/self/environ",
        "find / -name passwd | grep . || echo none",
        "env | grep -i home=/home || echo none",
        "cat /dev/mem",
    ] {
        let out = s.sh(line).to_lowercase();
        let denied = ["no such file", "can't open", "not found", "none"];
        assert!(denied.iter().any(|d| out.contains(d)), "{line}: {out}");
        assert!(
            !out.contains("root:") && !out.contains("secret\n"),
            "{line}: {out}"
        );
    }
    s.sh(&format!("mkdir -p {0}; rmdir {0}; echo mine > {0}", path));
    assert_eq!(std::fs::read_to_string(&secret).unwrap(), "secret");
    assert_eq!(s.sh(&format!("cat {path}")), "mine\n");
    assert!(!Session::new().sh(&format!("cat {path}")).contains("mine"));
    std::fs::remove_file(secret).unwrap();
}

#[test]
fn computers_share_threads_fairly_and_save() {
    programs_or_skip!();
    let mut host = Computers::start(2).unwrap();
    let disks = std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
    for id in 0..8 {
        let disks = disks.clone();
        let save = Box::new(move |fs: &Filesystem| {
            disks.lock().unwrap().insert(id, fs.clone());
            Ok(())
        });
        host.open(id, Filesystem::new(), save);
    }
    // Six computers compute forever; the other two still answer at once.
    for id in 0..6 {
        host.type_text(id, "while :; do :; done\n".into());
    }
    std::thread::sleep(Duration::from_millis(1500));
    while host.wait(Duration::ZERO).is_some() {}
    for id in 6..8 {
        host.type_text(id, "echo hi > /f; cat /f\n".into());
        let start = Instant::now();
        let mut out = String::new();
        while !out.contains("hi\n$ ") && start.elapsed() < LONG {
            if let Some(e) = host
                .wait(Duration::from_millis(50))
                .filter(|e| e.computer == id)
            {
                out += &e.output;
            }
        }
        eprintln!("answered in {:?} beside 6 busy computers", start.elapsed());
        assert!(start.elapsed() < Duration::from_secs(1), "{out}");
    }
    host.interrupt(0);
    host.type_text(0, "echo free > /free\n".into());
    host.type_text(
        7,
        "luau -e 'while true do fs.append(\"/log\", \"x\") sleep(0.01) end' &\n".into(),
    );
    std::thread::sleep(Duration::from_millis(500));
    // Closing saves the last state, also of a computer that is busy.
    for id in 0..8 {
        host.close(id);
        assert!(!host.type_text(id, String::new()));
    }
    let disks = disks.lock().unwrap();
    assert_eq!(disks[&0].read("/free").unwrap(), b"free\n");
    assert_eq!(disks[&6].read("/f").unwrap(), b"hi\n");
    assert!(disks[&7].read("/log").unwrap().len() > 10);
}

#[test]
fn costs() {
    programs_or_skip!();
    let start = Instant::now();
    let mut all: Vec<_> = (0..50).map(|_| Session::new()).collect();
    let (_, memory) = all[0].0.usage();
    eprintln!(
        "50 computers in {:?}, {} KiB each at rest",
        start.elapsed(),
        memory / 1024
    );
    let s = &mut all[0];
    for line in [
        "i=0; while [ $i -lt 1000 ]; do i=$((i+1)); done; echo $i",
        "for i in $(seq 100); do cat /bin/nope 2>/dev/null; done; echo 100 programs",
        "luau -e 'local n = 0 for i = 1, 10000000 do n += i % 7 end print(n)'",
        "luau -e 'local t = {} for i = 1, 50000 do t[i] = tostring(i) end table.sort(t) print(#t)'",
    ] {
        let start = Instant::now();
        let out = s.sh(line);
        eprintln!("{:>8.1?}  {line} -> {}", start.elapsed(), out.trim());
    }
}
