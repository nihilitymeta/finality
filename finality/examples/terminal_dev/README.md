# Developer terminal (opt-in)

Build `horizon-game` with `--features dev-terminal`, install this folder as
`horizon-mods/finality_terminal_dev`, and enable it in `horizon-mods.txt`.
`/terminaldev` requires operator permission level 4 and opens the window; F8 toggles UI input.
**Non-production only:** there is no event rate limiting, so use only on trusted
developer servers with trusted operators. This is a developer fixture, not a
player-programmable computer. It never starts a host process,
worker, Luau program, or game command.

The native parser and executor support bounded pipelines and the builtins
`help`, `echo`, `cat`, `ls`, `write`, and `rm`. Paths must be absolute virtual
paths (`/notes`); no host filesystem access exists. For example,
`echo hello | write /notes`, then `cat /notes`. `cat` and `write` consume pipeline
input. Shell redirections are currently rejected. `clear` and `exit` are local
UI controls.

The server binds execution to the authenticated panel sender, not a UUID in
client input. Each connected player gets a separate bounded in-memory VFS; at
most 32 namespaces exist concurrently. Files are discarded on player leave and server stop; they survive window close
and script reload while the runtime remains alive. Scrollback is cleared on player
leave or script reload and is otherwise held in the script runtime. There is **no persistence** or durable save. The VFS has
256 files, 64 KiB per file and 1 MiB total per player; shell streams are limited
to 64 KiB. New sessions are rejected when all 32 slots are occupied; existing sessions continue
working. Slots are released on player leave or server stop. Session allocation
failures and parsing/execution errors are shown. Pipelines execute left to right
and are **not atomic**: writes or removals in earlier stages are not rolled back
if a later stage fails or output exceeds its limit.
This developer-only bridge is available only to the named fixture while handling
its panel key event; trusted server mods are not a security boundary.

In builds with `dev-computer-fixture`, this mod also provides the window that opens when a player
right-clicks a [developer computer](../computer_fixture/README.md). That window is not limited to
operators, and its files live in the block's volume.
