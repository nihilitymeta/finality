# A herd that can split and regroup

`herd.luau` is a decision helper, not a registered mod. Copy it into `scripts/`
and require it from a goal. It never enumerates the world, changes membership,
or starts a path. The mod supplies observations and owns the action.

Keep **membership** separate from **contact**. A calf still has a parent when
they lose sight of each other. A stranger walking past is nearby but has no
vote in where the family goes. A solitary animal can leave the herd without
deleting its family relationships.

## Inputs

Use the [social goal API](../../docs/social.md) to assign a herd and family.
Store individual bonds in the mod's persistent data keyed by `mob:social_id()`.
A runtime mob ID can change across reloads.

For each sensed companion, pass a record like:

```lua
{
    position = lastObservedPosition,
    bond = 4, -- e.g. parent 4, familiar herd member 1, stranger 0
    heading = observedDirection, -- optional unit vector
    alarm = {tick = witnessedAt}, -- optional, first-hand reports only
}
```

The weights are **from the observer's perspective**. A calf can follow its
mother much more strongly than she follows it. Normalize `peer.velocity`
for heading; omit it for a stationary animal. Give a stranger zero bond
to keep personal space without following it. Filter observations by dimension,
range, sensory evidence and age before passing them in. `mob:nearby()` and
`mob:group_neighbors()` are level-local but do not establish perception.

On first detecting danger, call `mob:emit_signal("alarm", {group="herd"})`
from the witness's goal. Only include the report for an observer that sees or
hears the victim. Retain the original tick and expire old entries. A second-hand
report causes vigilance or regrouping; it gives no knowledge of the attacker.
Only set `threat` when this animal has its own evidence of the threat's position.

## Goal integration

This adapter considers visible herd members and their most recent calls.
`bonds` maps social IDs to the observer's trust weights. A mod can separately
handle calls from unseen animals as sounds.

```lua
local function observe(mob, bonds)
    local herd = mob:group_neighbors("herd", 24)
    if not herd then return {} end
    local calls, seen = {}, {}
    for _, call in ipairs(mob:signals("alarm")) do
        if call.strength >= 0.2 then calls[call.source] = call end
    end
    for _, peer in ipairs(herd.members) do
        if mob:has_line_of_sight(peer.position + vector.create(0, 1, 0)) then
            local moving = vector.magnitude(peer.velocity) > 0.01
            table.insert(seen, {
                position = peer.position,
                bond = bonds[peer.social_id] or 1,
                heading = moving and vector.normalize(peer.velocity) or nil,
                alarm = calls[peer.social_id],
            })
        end
    end
    return seen
end
```

```lua
local Herd = require("@my_mod/herd")
local adult = {spacing=2, rejoin=4, leash=12, alertTicks=60, memoryTicks=160}
local calf = {spacing=1, rejoin=2, leash=6, alertTicks=90, memoryTicks=100}

-- Invoke on a new movement decision, or when a new danger interrupts it.
-- `seen`, `danger`, and `interest` come from the mod's senses and motivations.
local function decide(mob, seen, danger, interest)
    mob.data.social = mob.data.social or {}
    local mode, prefs = Herd.decide(mob.data.social, horizon.ticks(), mob.position, {
        peers = seen, threat = danger, interest = interest,
    }, mob.baby and calf or adult)

    if mode == "watch" then
        mob:stop_navigation()
        return mode
    end
    -- If the mod already has a flee goal, let that goal own the emergency
    -- response instead of starting a second movement command here.
    local area = mob:reachable_area(7)
    if not area then return mode end
    local target
    if mode == "stray" or mode == "regroup" or mode == "flee" then
        target = area:best(prefs)
    else
        target = area:choose_weighted(math.random(), prefs)
    end
    if target then mob:navigate_to(target, 0.8) end
    return mode
end
```

Set `interest` to a sensed patch of food or something worth investigating.
The animal can drift away until it reaches `leash`, then it keeps returning
until it is within `rejoin`. Keep `rejoin` smaller than `leash` to prevent
repeated switching at the boundary. These are decision thresholds, not fences.
The remembered center expires after `memoryTicks` without contact. When
separated by a wall, prefer native routing toward a known reachable reunion
point; scoring local points by straight-line distance alone can stall at walls.

In an existing goal selector, use the returned mode to choose who owns movement.
For example, a flee goal preempts grazing, a watch goal controls gaze, and a
wander goal handles `space`, `follow`, `stray` and `graze`. Evaluate once per
decision and share its result. Stagger routine decisions by animal, and let
fresh danger interrupt without waiting for the next grazing timer.

For permanent departures, have the mod track separation time, age, resources
and independent companions. Change the herd ID only after an explicit decision
to leave or join. Loss of sensory contact alone can just mean an unloaded chunk.

The example's transitions are tested with `cargo test -p finality-lua --test smoke herd_example`.
