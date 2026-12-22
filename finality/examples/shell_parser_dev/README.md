# Developer-only shell parser check

This trusted mod runs fixed parser fixtures at startup and writes a `SHELL_DEV|ok|...`
line to the server log. No player command or input, shell execution, host capability, or
worker is involved. A redirection is counted, not performed. It is not a computer mod.
The feature exposes pure syntax counts to all trusted Luau mods in that build, so use only
in a controlled developer environment and remove the feature for normal builds.

Build (from the repo root):

```sh
cargo build --profile fast -p horizon-game --features dev-shell-parser
```

Copy this folder to `<game-dir>/horizon-mods/finality_shell_parser_dev` and enable it in
`horizon-mods.txt`, then launch the game or dedicated server with prepared resources. Look
for `SHELL_DEV|ok|stages=2|words=3|redirections=1|invalid=rejected` in the log. Without
the feature the mod logs `SHELL_DEV|disabled` instead. The parser result is not an
approval to execute anything. See `finality/docs/shell-syntax.md`.
