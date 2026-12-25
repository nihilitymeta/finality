# Sight and hearing in Luau goals

An animal can hear something behind it, turn toward the disturbance and
then decide whether it recognizes a threat. The mod controls that decision.

```lua
-- In a goal callback, check a candidate supplied by the mod's threat logic.
local function investigate(mob, candidate)
    local now = horizon.ticks()
    if candidate then
        local point = candidate.position + vector.create(0, 1, 0)
        if mob:can_see(point, 32, 210) then
            return "seen", candidate.position
        end
    end

    -- Keep the last sufficiently loud step for 40 ticks from its occurrence.
    local memory = mob.data.lastStep
    if memory and memory.dimension ~= mob.dimension then memory = nil end
    for _, step in ipairs(mob:heard("minecraft:step", 1.25)) do
        if step.strength >= 0.2 then
            if not memory or step.tick > memory.tick then
                local p = step.position
                memory = {tick=step.tick, dimension=mob.dimension, x=p.x, y=p.y, z=p.z}
            end
            break
        end
    end
    if memory and now - memory.tick >= 40 then memory = nil end
    mob.data.lastStep = memory
    if memory then
        mob:look_at(vector.create(memory.x, memory.y, memory.z))
        return "investigate"
    end
    return "calm"
end
```

Use a look goal for investigation. A confirmed sighting can trigger a flee
goal or a [social alarm](social.md). A step carries no identity or hostility.
Avoid emitting a new alarm every tick while the same threat remains visible.

## Sight

`mob:can_see(point, range?, fov?)` tests a world-space point against range
(default 24, 0–64 blocks), then a 3D cone around the host view vector,
then terrain. `fov` is the full angle in degrees (default 120, 0–360).
360 disables directional rejection. `mob.eye_position` is the host eye
position, falling back to 1.2 blocks above the feet. Aim at a point on the
target's body. There is no automatic test for partially exposed bodies.

Missing level or facing data prevents a sighting. The voxel test treats air,
water, plain glass and glass panes as transparent; other blocks and missing
block data obstruct sight. It does not model light or partial block shapes.
### Ray budget

`can_see`, `mob:has_line_of_sight` and `mob:raycast_blocks` share one budget of
**32 rays per goal callback**. A `can_see` call only costs a ray when the point
passes the range and cone checks. The 33rd ray raises a Luau error (it does not
return `false`, which would read as "blocked"); the budget resets every
callback. Reuse results, check only the few neighbours a decision needs, and do
not re-ask every tick for something that has not moved.

Within one callback the rays also share their reads: each block type is resolved
to a name once, and cells an earlier ray found clear are not read again. The
world cannot change inside a callback, so nothing is cached across callbacks.
`heard` keeps its own muffling rays and is not counted.

## Hearing

`mob:heard(kind?, sensitivity?)` returns up to 16 recent matching disturbances,
newest first. Omit the kind or pass nil for all supported events. Each record
has `kind`, `tick`, `position`, `strength` and `muffled`. Position is the
event's original location. Events caused by the listener are excluded when
the server identifies the source. Repeated reads do not consume events.

These are server game events, independent of client audio settings. Use the
`minecraft:` prefix with each name below.

| Default radius | Events |
|---:|---|
| 12 | step, swim, eat, drink |
| 16 | splash, hit_ground, block_open, block_close, block_place |
| 24 | block_destroy, projectile_shoot, projectile_land, entity_damage, entity_die |
| 64 | explode, lightning_strike |

Sensitivity (0–2, default 1) multiplies radius up to 64 blocks. Zero disables
hearing. Strength falls linearly to zero at the excluded outer edge. A
blocked straight path multiplies strength by 0.25 once, including glass;
the event's own voxel is ignored. This is a simple muffling model with no
reflections or material-specific absorption. Social signals retain their own
distance rules and are unaffected by walls.

Events become available next population snapshot for ten running ticks.
The runtime retains the newest 512 across all levels, partitioned by level
for queries. Distance and obstacles are evaluated when queried. Sample once
per decision and reuse the result; each matching in-range event can require
a block raycast. Store longer memories explicitly in `mob.data`.

For a bounded example that keeps disturbances, firsthand sightings and
secondhand reports distinct, see
[`memory.luau`](../examples/herding/README.md#stimulus-memory-and-habituation).
It deduplicates re-readable sound snapshots, decays confidence from the
original event tick, habituates repeated harmless noises, and only lets direct
sight or pain produce a threat position. Its state uses plain coordinates and
is covered by the entity NBT round-trip test.

## Populated sensory benchmark

Using the [prepared 26.4.1 environment](navigation.md), run:

```sh
cargo test --locked --profile fast -p horizon-client --lib finality_perception_load -- --ignored --nocapture
```

`SENSE` rows give case, population, callback median, callback p95 and separate
population preparation median in milliseconds (21 samples after three warmups).
One decision per stationary cow per sample. Vision checks a clear point, a
point behind a wall and a point behind the animal. Hearing exercises distant
events or a burst of explosions beyond a common wall. Mixed cases combine
vision and hearing. The fixture excludes navigation, movement and saving.

Median callback ms for the full population on the development machine:

| Case | 100 | 250 | 500 | 500 before tuning |
|---|---:|---:|---:|---:|
| Idle | 0.87 | 2.18 | 4.48 | 4.50 |
| Vision | 0.95 | 2.38 | 4.90 | 4.85 |
| 512 distant events | 0.98 | 2.50 | 5.07 | 5.14 |
| 16 sounds | 3.14 | 7.40 | 13.25 | 20.68 |
| Vision + one sound | 1.20 | 3.04 | 5.78 | 6.12 |
| Vision + 16 sounds | 3.24 | 7.59 | 13.35 | 22.01 |

For 500 cows with vision and 16 sounds, p95 went from 23.20 to 14.30 ms.
A repeat measured 13.53 ms median and 15.04 ms p95. Preparation cost about
0.43 ms separately. Hearing reuses clear voxel reads within a single call;
the benefit depends on how much the sound paths overlap. These are synthetic
stress cases. Stagger routine decisions and avoid repeated queries per goal.
