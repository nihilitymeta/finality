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

## Collective reports

A signal can carry an optional `report`: a bounded claim about where something
*is*, separate from where the caller *stands*. Use it to share water or danger
without any global herd registry. Each animal keeps its own memory; the report
only travels through the same local, next-snapshot signal delivery.

```lua
-- The witness shares what it saw. `subject` is the wolf, not the witness.
mob:emit_signal("danger", {group="herd", radius=24, report={
    subject=wolf_position, observed=horizon.ticks() - 3,
    incident="wolf@" .. tick, confidence=0.9,
}})

-- A herd member hears it and may pass it on, one hop further.
for _, call in ipairs(mob:signals("danger")) do
    local r = call.report
    if r and r.hops < 3 then
        mob:emit_signal("danger", {group="herd", report={
            subject=r.subject, observed=r.observed, origin=r.origin,
            incident=r.incident, confidence=r.confidence, hops=r.hops + 1,
        }})
    end
end
```

Fields (all validated at emission; limits are in ticks, blocks or bytes):

| Field | Rule |
| --- | --- |
| `subject` | Finite vector, each coordinate within ±3e7. Never replaced by the caller position. |
| `observed` | Integer game tick, not in the future and at most 600 ticks old. |
| `incident` | Required name (1–96 bytes). Unique per origin; a new event needs a new ID. |
| `origin` | `social_id` of the first observer. Omit when the sender is the origin. |
| `confidence` | 0–1 (default 1), the observer's belief at `observed`. |
| `hops` | Integer 0–3 (default 0). It must be 0 exactly when the sender is the origin. |

Invalid fields raise. Policy refusals return `false`: a fourth hop, a second
emission of the same incident by the same animal, a relay whose origin is
unknown to this runtime, a relay that changes the subject or `observed`, or one
with more confidence than the origin claimed, and a full ledger (1,024 active
incidents). The ledger is per mod, level and kind and expires incidents when
their observation passes 600 ticks. It is not saved: after a restart a chain in
flight cannot be extended, which fails safe.

Delivery adds `report` to `signals()` entries with `subject`, `observed`, `age`,
`origin`, `incident`, `confidence`, `hops` and `relayed`. In addition to the
usual level, mod, group and radius checks, a report is hidden when its origin is
the listener (a loop returning home) or when its observation is more than 600
ticks old, even if the signal itself has duration left. Only one copy per
kind, origin and incident is returned: the fewest hops, then the strongest
reception. So a loop or a late duplicate cannot refresh a listener's
confidence or expiry, and reports from different origins or incidents are
**never merged**, which keeps conflicting accounts distinguishable.

Provenance is what the receiver can tell, not what the engine can prove:
`hops == 0` means the sender claims it saw the subject itself, `relayed` means a
rumor. A relay cannot lower its `hops`, but nothing verifies that a sender
actually heard what it relays beyond the ledger rules above. Treat all reports
as evidence of a place to check, never as a confirmed target.

Normal knowledge stays per animal. A report only becomes knowledge when a goal
stores it (see `Memory.observe_report` in the [herding example](../examples/herding/README.md)).
An opt-in hive that shares one pool across a herd would be a separate policy
and is deliberately not part of this API.

### Walls and range

Local signals, collective reports included, ignore walls: a member behind a
cliff hears a call within `radius`. Vanilla game events are handled separately
by [hearing](perception.md), which does muffle by terrain. If a mod wants a
report to count only with a clear path, check `mob:has_line_of_sight` or a
reachable-area query before trusting it; the engine does not. Those checks
share a budget of 32 rays per goal callback (see
[perception](perception.md#ray-budget)), so check the few reports a decision
actually uses rather than every neighbour every tick.

### Contact, departure and rejoin

- **Loss of contact** (out of `radius`, or the signal expires): nothing more is
  delivered. Reports already stored in memory keep fading from `observed`.
- **Departure** (`set_group("herd", nil)`): live signals for that group stop
  reaching the animal, and it can no longer address the group (`emit_signal`
  returns false). What it already knows stays its own, including reports from
  others; call `Memory.forget(state, {channel="report"})` to drop those.
- **Rejoin** with the same key receives signals that are still live and
  duplicates of incidents it already remembers are ignored. A different key
  never receives the old group's calls.

## Reproducing the populated goal test

With the [prepared 26.4.1 environment](navigation.md), run:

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
