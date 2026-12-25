# Collective reports live check

Cows form one herd; the one with the lowest social ID shares a danger report
about a fixed point, and the herd relays it. Each cow logs its own memory as
`RL|boot` (first sight in a process) and `RL|change` lines. Used to compare
memory before a world save and after reopening it.

Copy `../herding/memory.luau` into `scripts/` before loading the mod; it is not
duplicated here. Install the folder as `horizon-mods/finality_reports_live/` in
a dedicated server folder and enable it with `mod.finality_reports_live:true`
in `horizon-mods.txt`. `horizon.log` lines go to `logs/latest.log`, not stdout.

Steps: start the server with prepared 26.4.1 resources, `forceload add -16 -16 16 16`,
summon five cows at `0 100 0` through `16 100 0` (the pen must be forceloaded or
no goal runs without a player), wait about 14 s, `save-all flush`, `stop`, start
again on the same folder, and compare each cow's `RL|boot` line with its last
`RL|change` line from the first run. They must match, no second `RL|witness`
may appear, and every cow's memory should reach `n=0` later (about 430 ticks
after the sighting with `halfLife = 100`).
