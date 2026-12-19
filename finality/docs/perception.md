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
The existing `has_line_of_sight` method is unchanged.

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
