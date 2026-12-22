# Offline computer foundations example

This developer-only harness exercises the real native shell parser and capability-injected
pipeline runner, then the existing worker supervisor and a fresh `player-worker` process.
It is **not a mod**, is not invoked by the game, and does not connect shell output to Luau.
Its commands, pipeline and source are hard-coded trusted fixtures. The worker discards return
values; a successful result says only that execution completed, not that it produced output.

From the repository root on Unix, using the same Cargo profile/target directory for both:

```sh
cargo build -p finality-lua --bin player-worker
cargo run -p finality-lua --example computer_foundations -- "${CARGO_TARGET_DIR:-target}/debug/player-worker"
cargo test -p finality-lua --test computer_foundations
```

Expected output includes `shell: hello computer (statuses [0, 0])` and
`worker: Complete`. The test uses Cargo's built worker binary. Supply only a trusted
worker executable. The worker supervisor currently does not launch workers on non-Unix.
This sample does not validate a built game or mod loading.

There is currently no mod-visible computer, shell or player-worker API: the supervisor is
crate-private, and the mod scripting runtime is a different, trusted-mod Luau environment.
Exposing an in-game command, panel, file, or player-authored source to the worker would be
unsafe and is deliberately not done. The worker is not an OS sandbox, runs with ambient
server privileges, and the synchronous supervisor must not run on a latency-sensitive game
thread. See [player-programs.md](player-programs.md) for missing isolation and lifecycle
controls, and [shell-syntax.md](shell-syntax.md) for shell limitations. A future integration
needs a security boundary, admission/lifecycle policy, and an explicitly designed host API;
this fixture does not provide them.
