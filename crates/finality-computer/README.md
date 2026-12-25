# finality-computer: in-game computers

A small Unix-like computer for one player at a time: real programs as sandboxed WebAssembly
processes over a virtual disk. Mods add them with `horizon.computer`: see [`computers.md`](../../finality/docs/computers.md).

| Program | What | License |
|---|---|---|
| `/bin/sh` | [dash](https://git.kernel.org/pub/scm/utils/dash/dash.git), the maintained Almquist shell (ash) | BSD (`mksignames.c`'s GPL output is replaced) |
| `/bin/vim` (`vi`, `view`) | [Vim](https://www.vim.org) 9.2, with highlighting for Luau, Lua, shell, awk and JSON | [Vim License](https://github.com/vim/vim/blob/master/LICENSE); a copy is at `/usr/share/vim/LICENSE` in the computer |
| `/bin/luau` | [Luau](https://luau.org) with `programs/luau.cpp` | MIT |
| 80 others | [toybox](https://landley.net/toybox/): `ls cat cp mv rm mkdir find grep sed awk sort uniq cut tr diff head tail wc xargs date sleep` ... | 0BSD |

BusyBox was not used: it is GPL-2.0-only, which does not combine with this repository's LGPL-3.0.

## Building the programs

```sh
crates/finality-computer/build-programs.sh   # Linux x86_64; needs a C compiler, make, autotools, ncurses headers, git, curl
```

It downloads pinned tools and sources and writes `.local/computer/out`, which `build.rs` embeds.
The results are not committed. Without them everything still builds, and computers say that their
programs are missing.

```sh
cargo run --release -p finality-computer --example session        # a computer in your terminal
cargo test -p finality-computer -- --nocapture --test-threads 1   # checks nothing without the programs
```

## Luau scripts

`luau file.luau args...`, `luau -e code`, `luau` alone for a prompt, or a script starting with
`#!/bin/luau`. Arguments arrive as `...`. Besides Luau's own libraries:

- `read()` a line (nil at the end), `write(...)`, `sleep(seconds)`, `exit(code)`
- `sh(command)` returns its output and exit status
- `fs.read fs.write fs.append fs.list fs.kind fs.mkdir fs.remove fs.rename`; failures raise errors
- `require("./module")`, relative to the requiring script

This is not the Luau of mods: no `horizon`, no game access.

## How it works

- Each process is one Wasmtime instance with its own memory. It can call only what `sys/port.c`
  and `sys/include/setjmp.h` import, plus arguments and environment. `src/process.rs` implements
  those calls on `src/kernel.rs`, which holds the disk, pipes and process table and touches nothing
  of the host.
- WebAssembly has no `fork`, `setjmp` or blocking calls. Binaryen's asyncify pass lets the host
  unwind a process's call stack into its memory and rewind it later. `fork` copies that memory to a
  new instance and rewinds both.
- Wasmtime pauses a process after a million instructions. What the host does for it (copying files,
  starting processes, drawing) is charged as instructions too. So nothing has to be killed for
  taking long: infinite loops just use up their computer's share. This is accounting, not a hard
  real-time limit.
- `src/terminal.rs` is the terminal: a line editor with history for ordinary programs, and an
  xterm-like screen with colours for programs that take over the window. It runs on the server;
  the game's window only draws rows of text and sends keys.
- `src/worker.rs` runs all computers on a few threads (the game uses a quarter of the cores, at
  most four). Computers on a thread take 2 ms turns. Each may use a fifth of a core on average, and
  one second at full speed after a rest.

## Limits

Per process 8 MiB of memory and 64 open files; per computer 24 processes, 32 MiB of process memory
and the disk's quotas (1 MiB, 64 KiB per file, 256 files); 1 GiB of process memory for all computers
of a server. The host's own bookkeeping comes on top of these: up to 1 MiB in pipes (and 4 KiB for each
pipe), 1 MiB of saved call stacks per program, and about 4 MiB of screen and scrollback per computer.

- One write draws for at most about 1 ms before others have a turn, however much its escape sequences ask for.
- A screen of more than 2000 differently coloured pieces loses the colours of its lower rows.

- Ctrl+C ends the current command and spares background jobs (`command &`). A program may handle
  Ctrl+C itself, as Vim does; Ctrl+Alt+C ends it regardless. `kill -9 -1` ends everything but the
  shell. A login shell that ignores Ctrl+C is replaced after a while.
- Vim replaces a file only once the new version is written, so a full disk does not cost the old one.
- Deleted files that programs still have open are kept, up to 1 MiB; beyond that deleting fails.
- A pasted line of more than 4096 characters is ignored as a whole, as is a paste over 16 KiB.
- A failed save is shown on the screen and tried again. If it still fails when the computer turns
  off, the changes since the last save are lost, and the server's log says so.
- dash has two patches, in `build-programs.sh`: background jobs are spared, and the computer can
  tell a prompt from the `read` command.

## Known gaps

- Vim files are limited to 64 KiB like all others. It has no swap files, plugins, mouse, help
  files or system clipboard; paste with Ctrl+V while in insert mode.
- No Neovim: it needs libuv and LuaJIT, which do not run in this sandbox.
- No job control (`fg`, `bg`, Ctrl+Z), file times, owners, permissions or links.
- toybox marks `awk bc diff expr hexdump tr` as unfinished.
- Running programs and variables are lost when the computer is turned off or the world closes.
- The sandbox is Wasmtime's. Its bugs are the remaining risk, as for WebAssembly mods.
