# Computers

Finality can run small Unix-like computers inside the game: a block with a shell, common tools, Vim and Luau, and a
disk of its own. The engine adds no computer to the game. A mod declares a block of its own as one with
`horizon.computer`; without such a mod nothing of this runs, and `/recover` does not exist.

- [Using a computer](#using-a-computer), for players
- [Running a server with computers](#running-a-server-with-computers): safety, lost disks, backups
- [Adding one to a mod](#adding-one-to-a-mod)
- [How it works](#how-it-works), [limits](#limits) and [what has been tested](#what-has-been-tested)

## Using a computer

Place it and right-click it. One player uses a computer at a time: others are told who is using it, until that player
closes the window or goes more than 8 blocks away. Programs keep running when nobody is at the computer.

The keys below are the engine's. The window's buttons are the mod's; these are the example mod's.

| Key | Does |
| --- | --- |
| Up, Down | Recall earlier lines |
| Ctrl+C | End the current command; background jobs go on |
| Ctrl+Alt+C | End a program that ignores Ctrl+C |
| Ctrl+D | End the input, as for `cat > file` |
| Ctrl+L | Empty the screen |
| Ctrl+V | Paste, up to 16 KiB; the lines run one by one |
| Mouse wheel | Look back at what scrolled away |
| F8 | Give the keyboard back to the game; Escape goes to the program |
| **lock**, **×** | Lock the computer, close the window |

### Programs

`sh` (dash), `vim`, `luau`, and about 80 tools from toybox: `ls cat cp mv rm mkdir find grep sed awk sort` and so on.
There are no more to install: whoever builds the game decides which programs exist.

```sh
echo 'print("hello", ...)' > hello.luau
luau hello.luau world          # prints: hello world
ls | sort > names.txt          # pipes and redirection
while :; do date > now.txt; sleep 60; done &   # in the background
kill $!                        # end what was started last in the background
```

Luau scripts have Luau's own libraries and `read`, `write`, `sleep`, `exit`, `sh`, `fs` and `require("./module")`; see the
[crate's README](../../crates/finality-computer/README.md#luau-scripts). It is not the Luau of mods: there is no
`horizon` and no way to the game's world.

```lua
-- count.luau: how often each word occurs in a file
local counts = {}
for word in fs.read(...):gmatch("%a+") do
    counts[word] = (counts[word] or 0) + 1
end
for word, n in counts do
    print(n, word)
end
```

### Files

Files belong to the computer and go with its item: break it, carry it, place it elsewhere, and they are there. They are
saved at once at the prompt, and every 2 seconds while programs run. Running programs and shell variables are lost when
the computer turns off. It turns on when first used, and off when it is broken, when the world closes or, if it only
waits at its prompt, to make room for another.

### Locks

Anyone who can reach a free computer can use it, unless it is locked. The player who placed it can lock and unlock it
while using it. A locked computer opens only for them and for operators (permission level 4), who can also unlock it.

- The lock stays with the disk: if someone else breaks a locked computer and places it, it is still locked for them.
  Copies made by `/recover` are locked too.
- An unlocked computer belongs to whoever placed it last. One placed by no player, or before there were locks, cannot
  be locked: break it and place it again.
- A lock does not protect the block: anyone can break it and take the item. And whoever can read the server's files
  can read the disks.

## Running a server with computers

### Safety

Whatever players run in a computer is WebAssembly in Wasmtime. It can use the computer's disk, terminal, clock and
random numbers, and nothing else: no files, processes or network of the server, no commands, no world, and no mod
scripts. The Luau in a computer is a separate one, compiled into the sandbox. Memory, processes, disk and processor time have
[limits](#limits).

Only the server's operators decide which programs exist: players bring scripts, never WebAssembly.

What remains: bugs in Wasmtime itself or in the calls we give programs (`src/process.rs`, `src/kernel.rs`), and time
limits that are accounting rather than hard guarantees. Placing, opening or breaking a computer can also wait for
another computer's disk to be written, normally a few milliseconds.

### How a disk gets lost

The data stays in `<world>/finality-volumes`, but no block or item refers to it any more:

- `/setblock` over the block and `doTileDrops false` drop nothing.
- The dropped item despawns or burns.
- A crash or rollback between the ledger commit and the world save.

### Getting a lost disk back: `/recover`

A server command for permission level 4 (single player: with commands allowed).

- `/recover` or `/recover list [page]` lists the disks that seem lost, latest saved first, with the names
  at their top. Disks in use are left out, and empty ones only counted.
- `/recover delete <id>` says what is on a lost disk, and `/recover delete <id> confirm` deletes it for good. If an
  item with that disk still exists, a computer placed from it starts with an empty one.
- `/recover delete empty` counts the empty disks that no computer uses, and `/recover delete empty confirm` deletes them.
- `/recover <id>` gives you a computer with that disk; the start of the ID is enough. Use
  `/execute as <player> run recover <id>` to give it to someone else.

If the disk's computer is gone from its place, you get the disk itself, as if you had broken the computer.
Otherwise you get a copy and the original stays as it is and listed: nobody can tell whether a missing item
burned or lies in a chest, and a place whose chunk is not loaded cannot be checked. A disk in use is refused.
Deleting also refuses a disk whose place is not loaded: go there first.

No disk that holds something is deleted on its own, and copies count towards the 4096 disks of a world. A computer that is
broken with nothing on its disk, and not locked, leaves none: its item is like a new one. Empty disks whose computer
vanished some other way count until `/recover delete empty`.

### Backups and files on the server

Everything is in `<world>/finality-volumes`:

| File | Holds |
| --- | --- |
| `<id>.fvfs` | One disk |
| `owners-v1` | The ledger: which disk is where or in which item, who placed it, whether it is locked |
| `dimensions-v1` | Numbers of the dimensions that are not vanilla's; only there if one has had a computer |
| `.lock` | Keeps a second server out |

- Back up and restore the whole world together, with the server stopped. A restored ledger does not fit a newer world,
  and nothing detects that.
- If the ledger or the list of dimensions is damaged or missing, computers stay off for the whole world and the log
  says `[computer] disabled`. Disks are never guessed or replaced: restore the files from a backup.
- **Older builds:** builds from before locks cannot read a ledger that a newer build has changed. They keep computers off
  in that world; the disks stay as they are.
- A copied world has copies of all disks and tickets.

## Adding one to a mod

1. Declare the block in `data/<mod>/horizon/block/<name>.json`, as for any block. Its item comes with it.
2. In `scripts/init.luau`, make a `horizon.ui` window whose canvas has `keyboard = true`, and draw `screen` in it.
3. Tell the engine:

```lua
horizon.computer("my_mod:computer", {
    window = win,
    cell = { 8, 16 },          -- a character's width and height
    inset = { 8, 34, 8, 8 },   -- space left, above, right and below
})
horizon.on("computer_use", function(player, screen) ... end, "my_mod:computer")    -- right-clicked: open the window
horizon.on("computer_screen", function(player, screen) ... end, "my_mod:computer") -- draw this from now on
horizon.on("computer_close", function(player) ... end, "my_mod:computer")          -- walked away, or it is gone
```

`cell` and `inset` tell the engine how many rows and columns fit. `screen.rows` lists rows of
`{ at, width, text, color?, background? }` in character cells and `screen.cursor` is `{ row, column }` or nil, counted
from 0. Keys, text, pastes and scrolling in the window go straight to the computer; scripts do not see them.

A mod can only declare its own blocks, and a new one needs a restart. The engine opens the computer on right-click,
moves its disk with the item, and drops that item instead of the block's loot. Pistons cannot move computers.

Choose a block that drops without a tool (`"requires_tool": false`). If breaking it drops nothing, its disk is lost.

`screen.locked` says whether the computer is locked, and `screen.may_lock` whether this player may change that. For a
button, call `horizon.computer_lock(player, locked)`: it acts on the computer of your mod that the player is using. It
returns false if they may not, or if they changed it less than half a second ago; otherwise `computer_screen` follows.
The engine enforces the lock whether or not the mod shows it, so a mod without a button has computers that are never
locked.

## How it works

| Part | Where |
| --- | --- |
| Programs as sandboxed WebAssembly, processes, pipes, the terminal | [`crates/finality-computer`](../../crates/finality-computer/README.md) |
| Disks, the ledger, dimensions | `crates/finality-vfs`, [`vfs-volumes.md`](vfs-volumes.md), [`virtual-filesystem.md`](virtual-filesystem.md) |
| Blocks, items, players, locks, the script API | `crates/finality-lua/src/computer.rs` |
| `/recover` | `crates/finality-lua/src/computer/recovery.rs` |
| Example mod and a demo that checks itself | [`finality/examples/computer`](../examples/computer/README.md) |

Everything runs on the server. A key goes from the player's window to the server, which checks that they are using that
computer and are near it, and hands it to the computer's thread. There a program reads it and writes to the terminal.
Up to 25 times a second the changed screen goes back as rows of text, and the mod's script draws them in the window.

All computers of a server share a few threads of their own (a quarter of the cores, at most four), apart from the
game's. Each process is a WebAssembly instance that is paused after a while so that others have a turn. An endless loop
is therefore not killed: it only uses up its own computer's share.

### The programs

They are not in the repository. Released builds have them (`finality-programs.yml`). If you build the game yourself,
run `crates/finality-computer/build-programs.sh` (Linux) first. `build.rs` embeds them only if all are there and match
the SHA-256 hashes in the `manifest` beside them. Otherwise the build warns and computers only say that their programs
are missing; with `FINALITY_REQUIRE_PROGRAMS=1`, as in the release workflows, the build fails.

### Blocks, items and disks

The block stores nothing. The ledger alone says which disk belongs to a place (dimension and position), so a copied
block has no way to another disk.

- **Break (any path that drops loot, and creative players):** the server looks the volume up by dimension and position,
  detaches it, and drops the computer with the volume ID and a one-use ticket in `custom_data`.
- **Place:** the ticket is consumed and the same volume is bound with a new generation.
- **Copied items:** only the first placement gets the volume. Later copies place a block without a
  disk, say so, and drop the copied item again.

Every use of a disk names the placement it is for, so a computer that has lost its disk to another place can no longer
write to it. Dimensions are known by name and have a number in the ledger that is never given to another.

## Limits

A screen that makes the terminal fail (some wide characters at its edge do) is emptied. After three times the computer shows
`?` for all that is not plain ASCII until it is turned on again: each failure is a panic in the server's log.

| What | Limit |
| --- | --- |
| Disk | 1 MiB, 256 files and directories, 64 KiB per file |
| Processes of a computer | 24, with 8 MiB of memory each and 32 MiB together |
| Processor time | A fifth of a core on average, a second at full speed after a rest |
| Screen | 20 × 4 to 250 × 100 characters, 500 lines to scroll back |
| Computers turned on at once | 64 in a world, with 1 GiB of process memory |
| Disks | 4096 in a world, lost and empty ones included |

The [crate's README](../../crates/finality-computer/README.md#limits) has the finer ones, and what the programs cannot do.

- Dimensions are known by name: if a mod renames one, the computers in it lose their disks (`/recover` has them).
- Breaking a computer and closing the world wait until its disk is saved.
- A computer keeps running when its chunk unloads, and after `/setblock` replaced it.
- If the disk cannot be saved when a computer is broken, its last changes are lost (logged).
- Tickets are visible to clients in item data. They are single use, not a permission check.

## What has been tested

As of December 2026:

| | Linux | Windows |
| --- | --- | --- |
| Automated tests of programs, disks and scripts | Pass | Pass, but not yet run with locks |
| In the real game | Placing, breaking, restarting, Vim, two players, a custom dimension, `/recover`, locks | **Never played** |

- **Windows:** the release workflow runs the tests on every build. Nobody has played with computers on a real Windows PC
  yet ([#17](https://github.com/nihilitymeta/finality/issues/17)). To check: open, type, save, lock, break and place
  again, restart.
- **Linux:** the game was played with software rendering, in single player and over LAN. A dedicated server has not been
  tried with the current version.
- Using a locked computer as an operator is covered by an automated test only.

To test a change:

```sh
crates/finality-computer/build-programs.sh   # once
FINALITY_REQUIRE_PROGRAMS=1 cargo test --release -p finality-computer -p finality-vfs -p finality-lua
```

Without the programs many of these tests pass without checking anything. For the real game, use the
[demo](../examples/computer/README.md#a-demo-to-watch).
