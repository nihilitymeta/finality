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

## Stimulus memory and habituation

`memory.luau` is the companion helper for evidence that outlives one query.
Keep its state under `mob.data`; it stores plain coordinates, dimensions and
original ticks, so it survives the normal entity-state NBT round trip. It never
queries the world or emits a signal.

```lua
local Memory = require("@my_mod/memory")
mob.data.stimulusMemory = mob.data.stimulusMemory or Memory.new()
local memory = mob.data.stimulusMemory
local now = horizon.ticks()

-- One sample per decision. heard() gives a disturbance location, not an
-- attacker ID, so do not attach a source to this observation.
for _, sound in ipairs(mob:heard(nil, 1.0)) do
    Memory.observe(memory, now, {
        sense = "hearing", kind = sound.kind, tick = sound.tick,
        position = sound.position, dimension = mob.dimension,
        strength = sound.strength,
    })
end

-- A social signal is secondhand. Its position is the caller's position.
for _, call in ipairs(mob:signals("alarm")) do
    Memory.observe(memory, now, {
        sense = "report", kind = call.kind, tick = call.tick,
        position = call.position, dimension = mob.dimension,
        strength = call.strength, source = call.source,
    })
end
```

For sight, pass a candidate your mod already chose, and set `danger` only when
your threat logic confirms it. `source` must be a stable `social_id`, not
`mob.id`. A pain observation can use `sense="pain"`; pain and confirmed danger
reset novelty to one.

`Memory.observe` returns `record, is_new, status`. Status is `new`, `incident`,
`coalesced`, `duplicate`, `stale` or `invalid`. Re-reading a ten-tick sound
snapshot returns `duplicate`/`stale` and does not refresh the memory. Use only
`new`/`incident` when deciding whether to start a new alarm, and still apply
your own once-per-incident guard rather than rebroadcasting every observation.

`Memory.recall(state, now, filter)` returns fresh records with lazy
`confidence`, `salience`, `age` and a reconstructed vector `position`. Filters
include `dimension`, `sense`, `channel`, `kind`, `source`, `direct`, `danger`,
`min_confidence` and `min_salience`. Channels are `disturbance`, `sighting`,
`report` and `pain`; reports always have `direct=false`.

`Memory.assess(state, now, {dimension=...})` maps memory to herd inputs:
`interest` comes from disturbances, `threat` only from direct sight/pain, and
`alert` is a table containing the strongest record's original `tick`. Pass
them without replacing the original tick:

```lua
local a = Memory.assess(memory, now, {dimension = mob.dimension})
local input = {peers = seen, interest = a.interest, alert = a.alert}
if a.threat then
    input.threat = {position = a.threat, tick = a.threat_tick}
end
local mode, prefs = Herd.decide(mob.data.herd, now, mob.position, input, profile)
```

The defaults keep eight records. Keys use dimension, sense, kind and either a
known social ID or a four-block coarse location. Confidence halves every 40
ticks from the original event tick; records below 0.05 confidence or beyond the
capacity are evicted weakest-first. Harmless repeated incidents reduce novelty,
while quiet recovers it (`recoveryTicks=120`, `habituationStep=0.25`). A
bare alarm's position is the caller's and is never promoted to a threat position. Use
`Memory.new({...})` to tune the plain-data configuration.

The memory and integration transitions are tested with:

```sh
cargo test -p finality-lua --test smoke stimulus_memory_dedupes_habituates_and_round_trips
```

## Collective knowledge

Herd members can pass on bounded reports of water or danger. Each animal still
keeps **its own** memory under `mob.data`; a report only becomes knowledge when
that animal's goal stores it. Nothing here builds a shared herd registry. See
[collective reports](../../docs/social.md#collective-reports) for the engine
rules (hop and age caps, per-incident ledger, delivery checks).

```lua
local id = mob:social_id()

-- 1. Share your own firsthand record. The report names the subject's position,
--    not yours, and keeps the original observation tick.
local seen = Memory.recall(memory, now, {direct = true, danger = true})[1]
local report = seen and Memory.report_for(memory, now, seen, {origin = id})
if report then
    mob:emit_signal("danger", {group = "herd", radius = 24, report = report})
end

-- 2. Hear the herd. Only the report's subject is stored, never call.position.
for _, call in ipairs(mob:signals("danger")) do
    local record, is_new = Memory.observe_report(memory, now, call, {
        dimension = mob.dimension,
    })
    -- 3. Pass a new item on once, one hop further. nil means: capped, faded,
    --    too old, or it came home to its origin.
    local onward = is_new and Memory.report_for(memory, now, record, {origin = id})
    if onward then
        mob:emit_signal("danger", {group = "herd", radius = 24, report = onward})
    end
end
```

What the memory records, for every report: `origin`, `incident`, `hops`,
`reported` (the sender's confidence) and `provenance`:

| provenance | meaning |
| --- | --- |
| `witnessed` / `heard` | This animal's own sight, pain or hearing. `direct = true`. |
| `reported` | A herd member says it saw the subject itself (`hops == 0`). |
| `rumor` | Relayed at least once (`hops >= 1`). |
| `reported` without `incident` | A bare alarm. The position is the caller's; it cannot be relayed. |

Belief is the sender's confidence times `hopDecay^hops` (default 0.7), and it
ages from the **original** observation tick, so a slow relay or a loop never
makes news look fresher. The call's reception `strength` only gates audibility
(`min_strength`, default 0.1). A report is never a `threat`: `Memory.assess`
returns the strongest one as `assessment.reported` (position, tick, origin,
incident, hops, provenance, confidence) for the mod to weigh. A second copy of
the same incident returns `duplicate`, never moves the tick, and at most
improves provenance when it arrived with fewer hops.

`Memory.conflicts(state, now, {kind = "danger"})` lists pairs of fresh reports
of one kind whose subjects are more than `conflictDistance` (16) apart. They are
not merged: choose by provenance, hops and confidence, or stay cautious of both.
Reports about water use the same calls; use your own `kind`, for example
`"water"`.

**Departure and rejoin.** Leaving a herd keeps the animal's own memory. Call
`Memory.forget(state, {channel = "report"})` to also discard what the herd told
it; its own sightings remain. On rejoining, still-live signals deliver again
and incidents it already holds are ignored as duplicates. Everything fades below
`expireBelow` (default 0.05) and is removed, so no report becomes permanent.

**Reload.** Records are plain data under `mob.data` and are saved with the
entity's AI state; signals and the engine's incident ledger are transient and
not saved. After a restart only an animal's own memory remains, and it keeps
aging from the **original** observation tick. The NBT round trip is covered by
tests, and a real world save/reopen was run on a dedicated 26.3 server with the
[`reports_live`](../reports_live/README.md) mod: five cows, one witness, one
relayed incident (one `reported` and three `rumor` copies, plus the witness's
own sighting). After `save-all`, stop and restart, every cow had exactly the
records it had before (provenance, origin, incident, hops, original tick,
subject), nothing was re-shared, and all of it expired on schedule.

Limits of that check: one run, five cows, a clean `save-all` then stop (not a
crash), and it exercises a mod's own memory, not a shared herd store, which
does not exist. Goal callbacks read the live game time before they run, so
`horizon.ticks()` is correct on the first tick after a load (it used to read 0
until the server's first tick; the live run now shows the real tick there).
`Memory.report_for` still returns `"future"` for a record newer than `now`
rather than letting `emit_signal` raise.

```sh
cargo test -p finality-lua --lib social
cargo test -p finality-lua --test smoke collective_reports
```

## Escaping to cover

When `Herd.decide` returns `flee`, use the same reachable scan to look for an
occluded cell instead of running in a straight line. `cover_from` must be the
last perceived threat position, such as `a.threat` from `Memory.assess`, not a
live entity lookup:

```lua
local area = mob:reachable_area(7, {cover_from = a.threat, cover_limit = 8})
local target = Herd.cover_target(area)
if target then
    mob:navigate_to(target, 1.0)
    return
end
-- No confirmed cover: fall back to the flee preference or another escape.
```

`Herd.cover_target(area)` returns the cheapest confirmed cover position and its
evidence record, or `nil` when none is known. Candidates come only from the
reachable snapshot, so an occluded refuge beyond a wall or outside the travel
budget is not considered. `unknown` means the ray crossed unloaded terrain and
is not confirmed cover. The scan happens once; reuse `area` for any other
destination scoring in the same callback.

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
        if mob:can_see(peer.position + vector.create(0, 1, 0), 24, 270) then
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
The stimulus-memory and save/load checks use the
`stimulus_memory_dedupes_habituates_and_round_trips` test in the same file.
