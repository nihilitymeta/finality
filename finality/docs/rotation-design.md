# Mod-controlled mob rotation: design sketch

Status: **proposed**, not an implemented API. The only implemented additions
are the goal-time read-only `head_yaw`, `head_pitch` and `body_yaw` snapshots
documented in [scripting.md](scripting.md). `mob:look_at` requests the
engine's existing look control; it does not guarantee an independent body
pose or a turn at a specified speed.

## Problem and scope

A mod may want a stationary glance, a deliberate turn before moving, or a
head tracking a target while the mob walks. The current goal interface cannot
independently request a bounded body turn or hold the body during a glance.
Server-side pose alone is not sufficient: remote clients interpolate head
updates and reconstruct body rotation from received movement and rotation.
A local fix must not silently change vanilla mobs or rely on edits to cached
entity-type assets.

The initial target is **goal-scoped, opt-in control for a mob owned by that
goal**, not arbitrary manipulation of other entities. Vanilla behavior remains
the default when no mod requests control.

## Proposed contract to evaluate

- Separate a head-look request from a body-facing request. A body turn should
  have an explicit finite angular limit in degrees per game tick, using the
  shortest wrapped path. An optional head/body offset limit must be
  species-aware and bounded; invalid numbers must be refused.
- Define a stationary head-only mode and a body-follow mode explicitly.
  Movement, riding, species-specific rotation, competing goals, cancellation,
  death, unloading and hot reload need deterministic precedence. The engine
  must release any override when its owner stops or is preempted.
- A request should have a bounded lifetime or be renewed by the active goal.
  The actual authoritative pose must remain readable separately from the
  request. An unavailable pose or a refused request must not be reported as
  a successful turn.
- Server validation and client synchronization are required before claiming
  the same result in singleplayer and multiplayer. Specify late tracking,
  packet loss/order, existing vanilla clients, client interpolation, and
  whether a client can observe an override after tracking begins.
- Separate gameplay-facing orientation from render-only smoothing. A client
  must not change server sight, movement, hitboxes or AI decisions merely to
  improve appearance. Frame interpolation and game-tick angular limits are
  different controls.

No method names, defaults, serialization format or network compatibility
promise are committed by this sketch.

## Evidence and acceptance

The parasite mod's `tests/rotation_scene.lua` measures an isolated look/turn
sequence, and `tests/wander_live_scene.lua` exercises its wander callbacks.
One direct reversal showed a 180-degree server body-yaw change between samples
two ticks apart; pre-aligning with native look control reduced that measured
change in that specific scene. This does not characterize all mobs, network
conditions or rendered frames.

Before shipping an API, add deterministic tests for head-only glances,
stationary body turns, walking transitions, speed limits, pitch, neck limits,
angle wrapping, cancellation, competing goals and reload. Test server pose,
integrated client and remote client, including late tracking and a vanilla
client where supported. Compare actual frame/tick poses rather than relying
solely on logs of requested angles. Benchmark many active mobs and preserve
the existing behavior when control is not requested.
