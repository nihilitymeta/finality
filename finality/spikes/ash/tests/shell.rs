//! Needs ASH_WASM (build.sh); run with `--release`.
use finality_ash_spike::{Limits, Program, Shell};
use finality_vfs::Filesystem;
use std::sync::OnceLock;
use std::time::Instant;

fn program() -> &'static Program {
    static P: OnceLock<Program> = OnceLock::new();
    P.get_or_init(|| {
        Program::new(&std::fs::read(std::env::var("ASH_WASM").expect("ASH_WASM")).unwrap()).unwrap()
    })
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
    let mut s = shell();
    run(&mut s, ""); // the first prompt
    for (line, want) in [
        ("x=5; echo $((x * 8 + 2))", "42\n"),
        ("echo one > /a; echo two >> /a; cat /a | wc", "2\n"),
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
            "echo x > /d/f; cd /d; ls; cat f; pwd; cd ..; pwd",
            "f\nx\n/d\n/\n",
        ),
        ("echo /*", "/a /d /s.sh\n"),
        ("seq 9 | head -n 1 & wait; echo done", "1\ndone\n"),
        ("set -- a b; echo $# ${2#b}x ${nope:-no}", "2 x no\n"),
        (
            "echo err >&2 2>/dev/null; nosuch 2>/e; cat /e | wc",
            "err\n1\n",
        ),
        (
            "eval 'echo $((1+1))'; ${bad?oops} ; echo no",
            "2\nsh: 15: bad: oops\n",
        ),
        ("echo still $x", "still 5\n"),
    ] {
        assert_eq!(run(&mut s, line), want, "{line}");
    }
}

#[test]
fn hostile_programs_are_stopped() {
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
        run(&mut s, "echo keep > /keep");
        let start = Instant::now();
        let out = run(&mut s, attack);
        assert!(start.elapsed().as_secs() < 5, "{attack}");
        assert!(out.len() < 70_000, "{attack}");
        // The computer stays usable and keeps its files.
        s.ctrl_c();
        assert!(
            run(&mut s, "cat /keep").contains("keep"),
            "{attack}: {}",
            s.run("cat /keep")
        );
    }
}

#[test]
fn only_the_virtual_disk_is_reachable() {
    let mut s = shell();
    std::fs::write("/tmp/ash-spike-secret", "secret").unwrap();
    for line in [
        "cat /etc/passwd",
        "cat ../../../../etc/passwd",
        "cat /tmp/ash-spike-secret",
        "ls /home",
        "/usr/bin/id",
        ". /etc/profile",
        "cat /proc/self/environ",
    ] {
        let out = run(&mut s, line);
        assert!(
            out.contains("InvalidPath") || out.contains("NotFound") || out.contains("not"),
            "{line}: {out}"
        );
        assert!(
            !out.contains("root:") && !out.contains("secret\n"),
            "{line}: {out}"
        );
    }
    run(&mut s, "echo mine > /tmp/ash-spike-secret");
    assert_eq!(
        std::fs::read_to_string("/tmp/ash-spike-secret").unwrap(),
        "secret"
    );
    let mut other = shell();
    assert!(!run(&mut other, "cat /tmp/ash-spike-secret").contains("mine"));
}

#[test]
fn files_survive_in_a_new_shell() {
    let mut s = shell();
    run(&mut s, "echo 'greet() { echo hello $1; }' > /lib.sh");
    let mut next = Shell::new(program(), s.filesystem(), Limits::default()).unwrap();
    assert!(run(&mut next, ". /lib.sh; greet again").contains("hello again"));
}

#[test]
fn costs() {
    let start = Instant::now();
    Program::new(&std::fs::read(std::env::var("ASH_WASM").unwrap()).unwrap()).unwrap();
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
