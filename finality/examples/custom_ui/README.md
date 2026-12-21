# Custom UI example

Two windows drawn and styled from Luau with `horizon.ui`:

- `scripts/terminal.luau`: a terminal with its own title bar. Resizing it changes how many columns and rows it has. Every player has their own.
- `scripts/clock.luau`: a clock face for the world's time that scales with its window.

Install the folder as a mod, enter a world, alone or on a server that has the mod too, and run `/uidemo`: it opens the windows for the player who ran it. Press F8 to move the mouse and keyboard
between the windows and the game.

API: [`finality/docs/scripting.md`](../../docs/scripting.md#custom-windows-horizonui).
