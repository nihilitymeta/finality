//! These pass without checking anything if `build-wasm.sh` has not been run.
use finality_ash::{Computers, Limits, Program, Shell};
use finality_vfs::Filesystem;
use std::sync::OnceLock;
use std::time::Instant;

const WASM: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/ash.wasm"));
fn missing() -> bool {
    WASM.is_empty()
}
fn program() -> &'static Program {
    static P: OnceLock<Program> = OnceLock::new();
    P.get_or_init(|| Program::new(WASM).unwrap())
}
fn shell() -> Shell {
    Shell::new(program(), Filesystem::new(), Limits::default()).unwrap()
}
/// Output without prompts.
fn run(s: &mut Shell, line: &str) -> String {
    let start = Instant::now();
    let out = s.run(line).replace("$ ", "");
    eprintln!(
        "{:>10.2?}  {}",
        start.elapsed(),
        line.chars().take(70).collect::<String>()
    );
    out
}

#[test]
fn language() {
    if missing() {
        return;
    }
    let mut s = shell();
    s.settle(); // the first prompt
    for (line, want) in [
        ("x=5; echo $((x * 8 + 2))", "42\n"),
        ("echo one > /a; echo two >> /a; cat /a | wc -l", "2\n"),
        ("n=$(cat /a | head -n 1); echo got $n", "got one\n"),
        (
            "f() { echo hi $1; return 3; }; f bob; echo $?",
            "hi bob\n3\n",
        ),
        ("(x=9; echo $x); echo $x", "9\n5\n"),
        (
            "seq 5 | while read n; do echo $((n*n)); done | sort | head -n 2",
            "1\n16\n",
        ),
        (
            "echo 'echo $1; exit 4' > /s.sh; sh /s.sh yo; echo $?",
            "yo\n4\n",
        ),
        ("/s.sh direct", "direct\n"),
        (
            "mkdir /d; echo x > /d/f; cd /d; ls; cat f; pwd; cd ..; pwd",
            "f\nx\n/d\n/\n",
        ),
        ("echo /*", "/a /d /s.sh\n"),
        ("seq 9 | head -n 1 & wait; echo done", "1\ndone\n"),
        ("set -- a b; echo $# ${2#b}x ${nope:-no}", "2 x no\n"),
        (
            "echo err >&2 2>/dev/null; nosuch 2>/e; cat /e | wc -l",
            "err\n1\n",
        ),
        (
            "eval 'echo $((1+1))'; ${bad?oops} ; echo no",
            "2\nsh: 14: bad: oops\n",
        ),
        ("echo still $x", "still 5\n"),
        (
            "mkdir -p p/q; echo 1 > p/q/f; cp -r p r; mv r/q/f r/g; ls r; rm -r p; ls p",
            "g\nq/\nls: p: No such file or directory\n",
        ),
        (
            "echo x > nodir/f; mkdir a; rmdir r; echo $?",
            "sh: 17: cannot create nodir/f: Directory nonexistent\nmkdir: a: File exists\nrmdir: r: Directory not empty\n1\n",
        ),
        (
            "printf '3\\n10\\n2\\n' | sort -n | tail -n 2 | tee /t | grep -v 3; cat /t",
            "10\n3\n10\n",
        ),
    ] {
        assert_eq!(run(&mut s, line), want, "{line}");
    }
}

#[test]
fn hostile_programs_are_stopped() {
    if missing() {
        return;
    }
    for attack in [
        "while :; do :; done",
        "f() { f; }; f",
        "f() { f | f & }; f; wait",
        "while :; do sh -c 'while :; do :; done' & done",
        "x=a; while :; do x=$x$x; done",
        "while :; do echo spam; done",
        "while :; do echo spam; done | cat",
        "while :; do echo x >> /big; done",
        "i=0; while :; do i=$((i+1)); echo x > /f$i; done",
        "(((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((",
        "echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo deep)))))))))))))))))",
    ] {
        let mut s = shell();
        run(&mut s, "echo keep > /keep; v=kept");
        let start = Instant::now();
        let out = run(&mut s, attack);
        assert!(start.elapsed().as_secs() < 5, "{attack}");
        assert!(out.len() < 70_000, "{attack}");
        // The computer stays usable and keeps its files.
        let restarted = out.contains("restarted");
        s.ctrl_c();
        let after = run(&mut s, "cat /keep; echo $v");
        assert!(after.contains("keep\n"), "{attack}: {after}");
        assert!(restarted || after.contains("kept\n"), "{attack}: {after}");
        eprintln!(
            "{} {attack:.60}",
            if restarted { "RESTARTED" } else { "kept     " }
        );
    }
}

#[test]
fn only_the_virtual_disk_is_reachable() {
    if missing() {
        return;
    }
    let mut s = shell();
    std::fs::write("/tmp/finality-ash-secret", "secret").unwrap();
    for line in [
        "cat /etc/passwd",
        "cat ../../../../etc/passwd",
        "cat /tmp/finality-ash-secret",
        "ls /home",
        "/usr/bin/id",
        ". /etc/profile",
        "cat /proc/self/environ",
    ] {
        let out = run(&mut s, line);
        assert!(
            out.contains("No such file") || out.contains("not found") || out.contains("open"),
            "{line}: {out}"
        );
        assert!(
            !out.contains("root:") && !out.contains("secret\n"),
            "{line}: {out}"
        );
    }
    run(&mut s, "mkdir /tmp; echo mine > /tmp/finality-ash-secret");
    assert_eq!(
        std::fs::read_to_string("/tmp/finality-ash-secret").unwrap(),
        "secret"
    );
    let mut other = shell();
    assert!(!run(&mut other, "cat /tmp/finality-ash-secret").contains("mine"));
}

#[test]
fn files_survive_in_a_new_shell() {
    if missing() {
        return;
    }
    let mut s = shell();
    run(&mut s, "echo 'greet() { echo hello $1; }' > /lib.sh");
    let mut next = Shell::new(program(), s.filesystem(), Limits::default()).unwrap();
    assert!(run(&mut next, ". /lib.sh; greet again").contains("hello again"));
}

#[test]
fn costs() {
    if missing() {
        return;
    }
    let start = Instant::now();
    Program::new(WASM).unwrap();
    eprintln!("compile once: {:?}", start.elapsed());
    program();
    let start = Instant::now();
    let mut all: Vec<_> = (0..100).map(|_| shell()).collect();
    all.iter_mut().for_each(|s| drop(s.run("x=1")));
    eprintln!(
        "start 100 computers: {:?}, idle memory each: {} KiB",
        start.elapsed(),
        all[0].usage().1 / 1024
    );
    let mut s = shell();
    let start = Instant::now();
    run(
        &mut s,
        "i=0; while [ $i -lt 1000 ]; do i=$((i+1)); done; echo $i",
    );
    run(
        &mut s,
        "i=0; while [ $i -lt 100 ]; do i=$((i+1)); x=$(echo $i); done; echo $x",
    );
    eprintln!("1000 loops + 100 forks: {:?}", start.elapsed());
}

#[test]
fn ctrl_c_keeps_the_session() {
    if missing() {
        return;
    }
    let mut s = shell();
    s.settle();
    run(&mut s, "x=7");
    for waiting in [
        "cat",
        "cat | sort",
        "((((",
        "for i in 1 2",
        "echo 'open",
        "read y",
    ] {
        run(&mut s, waiting);
        let out = s.ctrl_c();
        assert!(
            out.ends_with("$ ") && !out.contains("restarted"),
            "{waiting}: {out:?}"
        );
        assert_eq!(run(&mut s, "echo $x"), "7\n", "{waiting}");
    }
    s.ctrl_c();
    run(&mut s, "trap 'echo caught' INT; cat");
    assert!(s.ctrl_c().contains("caught"));
}

#[test]
fn computers_run_in_the_background() {
    if missing() {
        return;
    }
    let host = Computers::start().unwrap();
    host.open(1, Filesystem::new());
    host.open(2, Filesystem::new());
    host.line(1, "while :; do :; done".into());
    host.line(2, "mkdir /d; echo hi > /d/f; cat /d/f".into());
    host.line(1, "echo $((6*7))".into());
    let wait = std::time::Duration::from_secs(30);
    let next = || host.next(wait).unwrap().unwrap();
    assert_eq!(next().output, "$ ");
    assert_eq!(next().output, "$ ");
    let late = next().output;
    assert!(
        late.contains("took too long") && late.ends_with("$ "),
        "{late:?}"
    );
    let two = next();
    assert_eq!((two.computer, two.output.as_str()), (2, "hi\n$ "));
    assert_eq!(two.disk.unwrap().read("/d/f").unwrap(), b"hi\n");
    let one = next();
    assert!(one.disk.is_none() && one.output.contains("42"));
}
