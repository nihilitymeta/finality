# Computer

A block that is a [small Unix-like computer](../../docs/computers.md) with a shell, common tools, Vim and Luau. The
mod brings the block, which faces whoever places it, its look, and the window in `scripts/init.luau`. Everything
else is the engine's `horizon.computer`.

1. Run `crates/finality-computer/build-programs.sh` once, then build `horizon-game`.
2. Install this folder as `horizon-mods/finality_example_computer` and add
   `mod.finality_example_computer:true` to `horizon-mods.txt`.
3. `/give @s finality_example_computer:computer`, place it and right-click it.

Keys: Up and Down recall lines, Ctrl+C interrupts, Ctrl+Alt+C ends a program that ignores it,
Ctrl+D ends input (`cat > file`), Ctrl+L empties the screen, the mouse wheel scrolls back, and pasted
lines run one by one. Escape goes to the program, not the game: F8 gives the keyboard back to the
game, and the × closes the window. `vim script.luau` edits a file.

Whoever placed a computer can lock it with **lock** in its title bar, so that only they and operators can use it.

## A demo to watch

[`demo`](demo) plays through losing two disks and getting them back in the real game, and checks each step.
Build `horizon-game` as above and `horizon-ctl` with `--profile fast`, then:

```sh
finality/examples/computer/demo/bundle.sh ~/recover-demo <prepared resources>
~/recover-demo/watch.sh           # about two minutes; PACE=2 for half the speed
~/recover-demo/play.sh            # the same build, to play yourself
```

It runs in a nested X window on a Wayland desktop, so it leaves your keyboard and mouse alone. It needs
Linux, `Xwayland` and Python 3, and `xdotool` where it is bundled. To take it to another machine, copy the
folder with links followed (`tar ch`).
