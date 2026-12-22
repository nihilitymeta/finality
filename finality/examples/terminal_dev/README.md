# Developer terminal UI prototype

This opt-in example tests a resizable egui-backed `horizon.ui` terminal, **not a
computer or shell**. `/terminaldev` opens it for the invoking player; F8 toggles
UI input. Type `help`, `players`, `time`, `clear`, or `exit` and press Enter.
Only these fixed Luau UI actions exist. Input is not evaluated as code or passed
to the native shell, parser, worker, host, or game-command executor. There are
no pipelines, files, redirection, or player programs.

Each player's bounded input and scrollback are held in server memory across
window close/reopen, but discarded on player leave, script reload or server
restart. This is not durable computer storage. The current mod API does not
expose the native computer/shell/VFS; a safe bridge would be required before
this can become a persistent playable computer. See
[`computer-foundations-example.md`](../../docs/computer-foundations-example.md).

Install by copying this folder into `<game-dir>/horizon-mods/finality_terminal_dev`
and adding `finality_terminal_dev` to `horizon-mods.txt`. Enter a world and run
`/terminaldev`. No `dev-shell-parser` feature is needed. Verify help and an
unknown command, resize, close/reopen, and check another player has a separate
session. This is a trusted developer fixture, not a sandbox/security boundary.
