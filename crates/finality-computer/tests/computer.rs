//! These pass without checking anything if `build-programs.sh` has not been run.
use finality_computer::{Computer, Computers, Disks, Input, Turn, available, prepare};
use finality_vfs::Filesystem;
use std::time::{Duration, Instant};

const LONG: Duration = Duration::from_secs(20);

fn ctrl(name: &str) -> Input {
    key(name, true)
}
fn key(name: &str, ctrl: bool) -> Input {
    Input::Key {
        name: name.into(),
        ctrl,
        shift: false,
        alt: false,
    }
}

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
        panic!(
            "still busy: {out} {:?} {:?}",
            self.0
                .screen()
                .0
                .rows
                .iter()
                .flatten()
                .map(|s| s.text.clone())
                .collect::<Vec<_>>(),
            self.0.usage()
        );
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
        assert!(self.0.feed(&format!("{line}\n")));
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
        ("echo /*", "/a /bin /d /s.sh /usr\n"),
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
    s.0.feed("by hand\n");
    s.0.input(ctrl("D"));
    s.settle();
    s.check(&[("cat /typed", "by hand\n")]);
    // Ctrl+D at the prompt does not end the shell.
    s.0.input(ctrl("D"));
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
        ("rm -r a d; ls | cat", "bin\nn\nusr\n"),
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
    s.0.feed("luau\n1 + 1\nx = 4\nprint(x)\n");
    let out = s.settle();
    assert_eq!(out, "> 2\n> > 4\n> ");
    s.0.input(ctrl("D"));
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
        s.0.feed(&format!("{line}\n"));
        s.for_a_while(brief);
        s.0.input(ctrl("C"));
        let out = s.settle();
        assert!(
            out.ends_with("$ ") && !out.contains("restarted"),
            "{line}: {out:?}"
        );
        assert_eq!(s.sh("echo $x"), "7\n", "{line}");
        assert!(s.0.at_rest(), "{line}");
    }
    s.0.feed("trap 'echo caught' INT; cat\n");
    s.for_a_while(brief);
    s.0.input(ctrl("C"));
    assert!(s.settle().contains("caught"));

    // A background job goes on through Ctrl+C, and the shell stays usable meanwhile.
    let mut s = Session::new();
    s.0.feed(
        "luau -e 'local n = 0 while true do n += 1 fs.write(\"/n\", `{n}`) sleep(0.01) end' &\n",
    );
    s.for_a_while(Duration::from_millis(200));
    s.0.input(ctrl("C"));
    s.for_a_while(Duration::from_millis(100));
    assert!(!s.0.at_rest());
    s.0.feed("cat /n; kill $!; wait; cat /n; echo ended\n");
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
        s.0.feed(&format!("{attack}\n"));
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
        s.0.input(ctrl("C"));
        s.for_a_while(Duration::from_millis(1500));
        s.0.input(ctrl("C"));
        s.for_a_while(Duration::from_millis(100));
        s.0.feed("\nkill -9 -1; echo ok; cat /keep/this/file\n");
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
        host.open(id, Filesystem::new(), save, None);
    }
    // Not the time to compile programs.
    Session::new().sh("cat /dev/null");
    // Six computers compute forever; the other two still answer at once.
    for id in 0..6 {
        host.input(id, Input::Text("while :; do :; done\n".into()));
    }
    std::thread::sleep(Duration::from_millis(1500));
    host.events();
    for id in 6..8 {
        host.input(id, Input::Text("echo hi > /f; cat /f\n".into()));
        let start = Instant::now();
        let mut out = String::new();
        while !out.contains("hi\n$ ") && start.elapsed() < LONG {
            for e in host
                .wait(Duration::from_millis(50))
                .into_iter()
                .filter(|e| e.computer == id)
            {
                out += &e.output;
            }
        }
        eprintln!("answered in {:?} beside 6 busy computers", start.elapsed());
        assert!(start.elapsed() < Duration::from_secs(1), "{out}");
    }
    host.input(0, ctrl("C"));
    host.input(0, Input::Text("echo free > /free\n".into()));
    host.input(
        7,
        Input::Text(
            "luau -e 'while true do fs.append(\"/log\", \"x\") sleep(0.01) end' &\n".into(),
        ),
    );
    std::thread::sleep(Duration::from_millis(500));
    // Closing saves the last state, also of a computer that is busy.
    for id in 0..8 {
        host.close(id).unwrap();
        assert!(!host.resize(id, 24, 80));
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

/// The screen as text.
fn screen(s: &mut Session) -> Vec<String> {
    let (screen, _) = s.0.screen();
    let line = |spans: &Vec<finality_computer::Span>| {
        let mut line = String::new();
        for span in spans {
            while line.chars().count() < usize::from(span.at) {
                line.push(' ');
            }
            line += &span.text;
        }
        line
    };
    screen.rows.iter().map(line).collect()
}

#[test]
fn vim_edits_files() {
    programs_or_skip!();
    let mut s = Session::new();
    s.0.input(ctrl("L"));
    s.sh("printf 'local a = 1\\nprint(a)\\n' > a.luau");
    s.0.resize(12, 50);
    s.0.input(Input::Text("vim a.luau\n".into()));
    // Not compiled yet.
    s.for_a_while(Duration::from_millis(1));
    s.for_a_while(Duration::from_millis(400));
    let shown = screen(&mut s);
    assert!(
        shown[0].starts_with("local a = 1") && shown[1] == "print(a)",
        "{shown:#?}"
    );
    // Highlighted.
    assert!(s.0.screen().0.rows[0][0].color.is_some());
    s.0.input(Input::Text("Goprint(a + 1)".into()));
    s.0.input(key("Escape", false));
    s.for_a_while(Duration::from_millis(100));
    s.0.input(key("Up", false));
    s.0.input(Input::Text("dd".into()));
    s.0.input(Input::Text(":%s/1/2/g\n".into()));
    s.for_a_while(Duration::from_millis(100));
    s.0.resize(20, 60);
    s.for_a_while(Duration::from_millis(200));
    let shown = screen(&mut s);
    assert!(
        shown[18].starts_with("~") || shown[19].contains("substitution"),
        "{shown:#?}"
    );
    s.0.input(Input::Text(":wq\n".into()));
    s.settle();
    s.check(&[
        ("cat a.luau", "local a = 2\nprint(a + 2)\n"),
        ("luau a.luau", "4\n"),
        ("ls -a / | cat", ".\n..\na.luau\nbin\nusr\n"),
    ]);
    let shown = screen(&mut s);
    assert!(shown.iter().any(|l| l.ends_with("vim a.luau")) && !shown.contains(&"~".into()));

    // Ctrl+C is Vim's own; Ctrl+Alt+C ends it whatever it does.
    s.0.input(Input::Text("vim\n".into()));
    s.for_a_while(Duration::from_millis(300));
    s.0.input(ctrl("C"));
    s.0.input(Input::Text(":while 1 | endwhile\n".into()));
    s.for_a_while(Duration::from_millis(100));
    s.0.input(ctrl("C"));
    s.for_a_while(Duration::from_millis(200));
    s.0.input(Input::Text(":r !seq 3\n".into()));
    s.for_a_while(Duration::from_millis(400));
    let shown = screen(&mut s);
    assert!(shown[1..4] == ["1", "2", "3"], "{shown:#?}");
    let Input::Key { name, .. } = ctrl("C") else {
        unreachable!()
    };
    s.0.input(Input::Key {
        name,
        ctrl: true,
        shift: false,
        alt: true,
    });
    s.settle();
    s.check(&[("echo back", "back\n")]);
    assert!(s.0.at_rest());
}

/// Found in review.
#[test]
fn programs_behave_as_on_any_unix() {
    programs_or_skip!();
    let mut s = Session::new();
    s.check(&[
        ("seq 10000 | tail -n 1; seq 10000 | wc -l", "10000\n10000\n"),
        ("exec 3>old; mv old new; echo hi >&3; cat new", "hi\n"),
        ("rm new; echo more >&3; cat new", "cat: new: No such file or directory\n"),
        ("echo kept > note; truncate -s 4294967296 note 2>/dev/null; cat note", "kept\n"),
        ("(echo x > missing/../note; echo x > note/) 2>/dev/null; cat note", "kept\n"),
        ("mkdir -p d/e; echo in > d/e/../f; cat d/./f ../d/f/", "in\ncat: ../d/f/: Not a directory\n"),
        (
            "luau -e 'fs.write(\"m.luau\", \"return )\") pcall(require, \"./m\") fs.write(\"m.luau\", \"return 42\") print(pcall(require, \"./m\"))'",
            "true\t42\n",
        ),
        ("luau -e 'print(select(\"#\", read()))' < /dev/null", "1\n"),
        ("sleep 60 & kill -0 -1 && kill -0 $! && echo alive; kill $!; wait; echo ended", "alive\nended\n"),
    ]);
    // More than a screen may be behind.
    let all = s.sh("seq 10000");
    assert!(
        all.starts_with("1\n2\n") && all.ends_with("\n10000\n"),
        "{}",
        all.len()
    );
}

#[test]
fn a_replaced_shell_is_a_program_like_any_other() {
    programs_or_skip!();
    let mut s = Session::new();
    s.0.feed("exec sleep 60\n");
    s.for_a_while(Duration::from_millis(100));
    assert!(!s.0.at_rest());
    let mut s = Session::new();
    s.0.feed("exec cat\n");
    s.for_a_while(Duration::from_millis(100));
    s.0.input(ctrl("D"));
    assert!(s.settle().ends_with("[shell restarted]\n$ "));
    assert!(s.0.at_rest());
}

#[test]
fn failed_saves_are_tried_again() {
    programs_or_skip!();
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let start = |fail: usize| {
        let tries = Arc::new(AtomicUsize::new(0));
        let count = tries.clone();
        let mut host = Computers::start(1).unwrap();
        let save = move |_: &Filesystem| match count.fetch_add(1, Ordering::SeqCst) {
            n if n < fail => Err("disk trouble".into()),
            n if n == 77 => panic!(),
            _ => Ok(()),
        };
        assert!(host.open(1, Filesystem::new(), Box::new(save), None));
        host.input(1, Input::Text("echo hello > note\n".into()));
        let begin = Instant::now();
        while tries.load(Ordering::SeqCst) == 0 && begin.elapsed() < LONG {
            host.wait(Duration::from_millis(20));
        }
        (host, tries)
    };
    let (mut host, tries) = start(1);
    assert_eq!(host.close(1), Ok(()));
    assert_eq!(tries.load(Ordering::SeqCst), 2);
    let (mut host, _) = start(50);
    assert_eq!(host.close(1), Err("disk trouble".into()));
}

#[test]
fn a_breakdown_stays_with_its_computer() {
    programs_or_skip!();
    let mut host = Computers::start(1).unwrap();
    host.open(1, Filesystem::new(), Box::new(|_| panic!("test")), None);
    host.open(2, Filesystem::new(), Box::new(|_| Ok(())), None);
    host.input(1, Input::Text("echo x > f\n".into()));
    let (mut off, mut out, start) = (false, String::new(), Instant::now());
    while !off && start.elapsed() < LONG {
        for e in host.wait(Duration::from_millis(50)) {
            off |= e.computer == 1 && e.off;
        }
    }
    assert!(off && !host.input(1, Input::Text(String::new())));
    assert!(host.close(1).is_err() && host.close(1).is_ok());
    host.input(2, Input::Text("echo fine\n".into()));
    while !out.contains("fine") && start.elapsed() < LONG {
        for e in host.wait(Duration::from_millis(50)) {
            out += &e.output;
        }
    }
    assert!(out.contains("fine"));
}

/// Work done on the host counts as well: no slice may take long.
#[test]
fn slices_are_short_whatever_a_program_does() {
    programs_or_skip!();
    for busy in [
        "luau -e 'fs.write(\"/a\", string.rep(\"x\", 60000)) while true do fs.append(\"/a\", \"\") fs.rename(\"/a\", \"/b\") fs.rename(\"/b\", \"/a\") end'",
        "luau -e 'while true do fs.list(\"/bin\") fs.kind(\"/a\") end'",
        "luau -e 'local s = string.rep(\"x\", 60000) while true do fs.write(\"/a\", s) fs.read(\"/a\") end'",
        "while :; do $(echo $(echo $(echo))); done",
        "yes",
        "luau -e 'while true do write(\"\\27[2J\\27[100S\\27[H\" .. string.rep(\"x\", 2000)) end'",
    ] {
        let mut s = Session::new();
        s.sh("for i in 1 2 3 4 5 6 7 8 9 10 11 12; do head -c 65000 /dev/zero > /big$i; done 2>/dev/null");
        s.0.feed(&format!("{busy}\n"));
        s.for_a_while(Duration::from_millis(50));
        let mut worst = Duration::ZERO;
        for _ in 0..300 {
            let start = Instant::now();
            s.0.run(Duration::from_millis(2));
            s.0.output();
            worst = worst.max(start.elapsed());
        }
        eprintln!("longest turn {worst:?}: {busy:.70}");
        assert!(worst < Duration::from_millis(60), "{busy}: {worst:?}");
    }
}

/// Found in the second review.
#[test]
fn files_and_the_screen_survive_mishaps() {
    programs_or_skip!();
    let mut s = Session::new();
    s.check(&[
        (
            "echo kept > f; echo new > f/. ; cat f",
            "sh: 1: cannot create f/.: Directory nonexistent\nkept\n",
        ),
        (
            "echo old > a; exec 3<a 4>>a; rm a; echo new >&4; cat <&3",
            "old\nnew\n",
        ),
        ("printf '\\303'; sleep 0.1; printf '\\251\\n'", "é\n"),
    ]);
    // A program waits for an answer: not the prompt.
    s.0.feed("read name; echo $name > answer\n");
    s.for_a_while(Duration::from_millis(100));
    assert!(!s.0.at_rest());
    s.sh("me");
    assert!(s.0.at_rest());
    // Nothing of a line that is too long is run.
    let line = format!("echo ok > {}note\necho after\n", " ".repeat(4085));
    s.0.input(Input::Paste(line));
    assert_eq!(s.settle(), "after\n$ ");
    assert!(s.0.disk().0.read("/n").is_err());
    // A long paste is typed bit by bit, all of it.
    let paste = (0..1400).map(|n| format!("echo {n}\n")).collect::<String>();
    let start = Instant::now();
    s.0.input(Input::Paste(paste));
    assert!(
        start.elapsed() < Duration::from_millis(10),
        "{:?}",
        start.elapsed()
    );
    assert!(!s.0.at_rest());
    let out = s.settle();
    assert_eq!(out.matches("\n$ ").count(), 1400);
    assert!(out.ends_with("1398\n$ 1399\n$ "));
    // Clearing the first row keeps the prompt.
    let mut s = Session::new();
    s.0.input(ctrl("L"));
    assert_eq!(screen(&mut s)[0], "$");
    s.0.input(Input::Text("draft".into()));
    s.0.print("notice\n");
    assert_eq!(screen(&mut s)[..2], ["$ notice", "draft"]);
}

#[test]
fn vim_keeps_the_old_file_until_the_new_one_is_written() {
    programs_or_skip!();
    let mut s = Session::new();
    s.sh("echo original > note");
    s.0.input(Input::Text("exec vim note\n".into()));
    s.for_a_while(Duration::from_millis(1500));
    assert!(screen(&mut s)[0].starts_with("original"));
    let big = ":call append(0, repeat(['1234567890'], 6600))\n:w\n";
    s.0.input(Input::Text(big.into()));
    s.for_a_while(Duration::from_millis(1000));
    let (disk, _) = s.0.disk();
    assert_eq!(disk.read("/note"), Ok(&b"original\n"[..]));
    assert_eq!(disk.list("/").unwrap(), ["note"]);
    // A write that fits, and force-ending what replaced the shell.
    s.0.input(Input::Text("\n:1,6600d\n:s/$/ more/\n:w\n".into()));
    s.for_a_while(Duration::from_millis(500));
    assert_eq!(s.0.disk().0.read("/note"), Ok(&b"original more\n"[..]));
    s.0.input(Input::Key {
        name: "C".into(),
        ctrl: true,
        shift: false,
        alt: true,
    });
    assert!(s.settle().ends_with("[shell restarted]\n$ "));
    assert!(s.0.at_rest());
}

/// Two disks; the second is not lost. Refuses once `refuse` is set.
struct Shelf {
    asked: bool,
    refuse: std::sync::Arc<std::sync::atomic::AtomicBool>,
}
impl Shelf {
    fn check(&self) -> Result<(), String> {
        let refuse = self.refuse.load(std::sync::atomic::Ordering::Relaxed);
        if refuse {
            Err("operators only".into())
        } else {
            Ok(())
        }
    }
}
impl Disks for Shelf {
    fn list(&mut self) -> Result<Option<usize>, String> {
        self.check()?;
        self.asked = !self.asked;
        Ok((!self.asked).then_some(2))
    }
    fn describe(&mut self, index: usize) -> Result<(bool, String), String> {
        self.check()?;
        Ok((index == 0, format!("disk {index}")))
    }
    fn load(&mut self, name: &str) -> Result<Filesystem, String> {
        self.check()?;
        let mut disk = Filesystem::new();
        match name {
            "ab12" => {
                disk.write("/src/main.luau", b"print(1)").unwrap();
                disk.mkdir("/empty").unwrap();
            }
            "ffff" => {
                for n in 0..finality_vfs::MAX_FILES {
                    disk.write(&format!("/{n}"), b"").unwrap();
                }
            }
            _ => return Err("no such disk".into()),
        }
        Ok(disk)
    }
}

#[test]
fn recover_copies_other_disks() {
    programs_or_skip!();
    let mut s = Session::new();
    let none = "recover: this computer has no access to other disks\n";
    s.check(&[("recover", none), ("recover ab12", none)]);
    assert_eq!(s.sh("ls -1 /"), "bin\nusr\n");
    let refuse = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    s.0.connect(Box::new(Shelf {
        asked: false,
        refuse: refuse.clone(),
    }));
    assert_eq!(s.sh("recover | head -n 1"), "disk 0\n");
    let hidden = s.sh("recover");
    assert!(
        hidden.contains("1 more") && !hidden.contains("disk 1"),
        "{hidden}"
    );
    assert!(s.sh("recover -a").starts_with("disk 0\ndisk 1\n"));
    let before = s.0.changes();
    let said = s.sh("mkdir /w; cd /w; recover ab12");
    assert!(said.contains("/w/lost-ab12"), "{said}");
    assert!(s.0.changes() > before);
    s.check(&[
        ("cd lost-ab12; ls -1; luau src/main.luau", "empty\nsrc\n1\n"),
        ("echo mine > src/main.luau; cd ..", ""),
        // Nothing is replaced, and nothing half done.
        (
            "recover ab12; cat lost-ab12/src/main.luau",
            "recover: files are in the way: name another directory\nmine\n",
        ),
        ("recover ab12 /new >/dev/null; ls -1 /new", "empty\nsrc\n"),
        ("recover 1234; ls -1", "recover: no such disk\nlost-ab12\n"),
        ("recover ../x 2>/dev/null; echo $?", "2\n"),
        (
            "recover ab12 /usr",
            "recover: the computer's own directories cannot be written\n",
        ),
    ]);
    assert!(s.sh("recover ffff").contains("do not fit"));
    assert_eq!(s.sh("ls -1"), "lost-ab12\n");
    // A full disk fits on an empty one.
    let mut empty = Session::new();
    empty.0.connect(Box::new(Shelf {
        asked: false,
        refuse: refuse.clone(),
    }));
    empty.sh("recover ffff /");
    assert_eq!(empty.0.disk().0.usage().0, finality_vfs::MAX_FILES);
    refuse.store(true, std::sync::atomic::Ordering::Relaxed);
    let no = "recover: operators only\n";
    s.check(&[
        ("recover", no),
        ("recover ab12 /q; ls -1 /q 2>/dev/null", no),
    ]);
}
