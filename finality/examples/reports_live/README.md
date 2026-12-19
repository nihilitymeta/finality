# Collective reports live check

Cows form one herd; the one with the lowest social ID shares a danger report
about a fixed point, and the herd relays it. Each cow logs its own memory as
`RL|boot` (first sight in a process) and `RL|change` lines. Used to compare
memory before a world save and after reopening it.

Copy `../herding/memory.luau` into `scripts/` before loading the mod; it is not
duplicated here. Run on a dedicated server with prepared 26.3 resources, summon
a few cows in a forceloaded chunk, `save-all`, stop, start again, and compare
the `RL|boot` lines with the last `RL|change` line per cow.
