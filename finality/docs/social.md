# Social perception in Luau goals

Groups are named slots on an animal. The mod decides when to form a group,
who belongs, and how strongly each member responds. No global registration
is necessary. These methods are available in goal callbacks.

```lua
-- Run once on formation. Pass the chosen keys to joining animals.
local founder = mob:social_id()
mob:set_group("herd", founder)
mob:set_group("family", founder)

-- Later, on an explicit decision to disperse:
mob:set_group("herd", nil) -- keeps family
-- On reunion, use the original herd key saved by the mod:
mob:set_group("herd", founder)
```

`mob:group(slot)` returns the key or nil. The slot and key must both match.
Use distinctive names for unrelated mods: groups can span species and mods.
Up to eight slots per animal; names, keys and signal kinds take 1–96 bytes
without NUL. A social ID is a UUID generated on first use (also on joining
or emitting). Like membership, it travels with the entity's saved AI state.
Reserve `mob.data.__finality_social` for the engine. Avoid duplicating it
when copying data to offspring. Runtime `mob.id` is only for live lookups.

## Observing neighbors

```lua
local family = mob:group_neighbors("family", 16)
if family and family.count > 0 then
    local closest = family.members[1]
    if mob:has_line_of_sight(closest.position + vector.create(0, 1, 0)) then
        mob:look_at(closest.position)
    end
end
```

The default radius is 24 blocks (allowed 0–64, inclusive). An unassigned
slot returns nil. An assigned slot returns `members` sorted by distance then
runtime ID, excluding self, and `count`. Nonempty results also include
`center`, mean `velocity` and `spread` (root mean square distance from center).
Velocity is in blocks per tick, zero when unavailable. `mob:nearby` and
`mob:nearest` also expose velocity and an optional `social_id`.

`mob.dimension` is the current dimension ID when known. Group peers come
from the last server snapshot of that level. Own membership changes immediately;
peers see them on the next publication. Members outside loaded areas or range
disappear from observations without leaving the group. The snapshot uses
16-block cells; ordinary nearby queries still prefer live host reads.
Group statistics include obscured animals. Filter individual observations
before using them for sight, trust or memory.

## Local signals

```lua
-- On a new firsthand sighting, once per incident:
mob:emit_signal("alarm", {group="family", radius=24, duration=40, strength=0.9})

-- In another animal's goal:
for _, call in ipairs(mob:signals("alarm")) do
    if call.strength > 0.25 then
        mob.data.alertUntil = math.max(mob.data.alertUntil or 0, call.tick + 60)
    end
end
```

Signals appear next snapshot, stay at the emission position, and expire
after `duration` running ticks (integer 1–200, default 20). `group` is an
optional slot; the sender's key at emission must match the receiver's current
key. Without it, any other animal in the same mod and level can receive the
call within `radius` (default 16, positive up to 64). Strength (0–1, default 1)
falls linearly to zero at the excluded outer edge. No wall occlusion or
automatic relaying. `signals()` returns all kinds, oldest first, with `kind`,
`source` (social ID), `position`, `distance`, received `strength` and original
`tick`. Reading does not consume a call. The position belongs to the caller;
the listener must discover the threat independently.

Emission returns false for missing level or requested membership, duplicate
source/kind in one tick within a mod, or a full queue (1,024 active and pending
signals across the runtime). Invalid parameters raise a Luau error. Calls
are transient. See the [herding example](../examples/herding/README.md)
for translating observations into decisions.

## Reproducing the populated goal test

With the [prepared 26.3 environment](navigation.md), run:

```sh
cargo test --locked --profile fast -p horizon-client --lib finality_social_populated_goals -- --ignored --nocapture
```

The fixture places 100 stationary cows in one herd with ten families. It
checks a two-tick family alarm, identity continuity, nearest lookup and herd
size during warmup. Over the following 41 samples, 100 goal callbacks each
querying nine relatives and checking for expired alarms took **2.34 ms median,
2.36 ms p95** on the development machine. This excludes collecting and
publishing the snapshot, active alarm bursts, sensory checks, pathfinding,
movement and saving. It is a callback benchmark, not a server tick budget.
