# Blank-AI Mob Templates

Upstream Horizon lets content mods declare living entity types by copying a vanilla mob template, which brings along that vanilla mob's AI goals and targets. Finality adds three **blank-AI** templates so custom mobs start with an empty goal/target selector before `EntityPart` / Luau goals attach.

## Available blank templates

| Template ID | Backing vanilla template | Intended use |
| --- | --- | --- |
| `horizon:mob` | `minecraft:wandering_trader` | Ground-based custom mobs |
| `horizon:flying_mob` | `minecraft:parrot` | Goal-driven flying mobs (unlike brain-driven `allay`) |
| `horizon:swimming_mob` | `minecraft:dolphin` | Swimming/aquatic custom mobs |

## `blank_ai` on other templates

`"blank_ai": true` in an entity type's JSON clears the vanilla goal and target selectors of any other living template.
It clears nothing else, so it only makes a mob blank whose AI is all goals:

| Templates | With `blank_ai` |
| --- | --- |
| `minecraft:villager`, `warden`, `breeze`, `creaking` | **Keep their vanilla AI.** A brain drives them and they have no goals to clear. Luau goals still run, but compete with the brain for navigation |
| `minecraft:piglin`, `hoglin`, `piglin_brute` | Movement and attack goals are cleared. Sensing, reactions to being hit and zombification stay; a piglin that is hit can still call others to attack |
| `minecraft:wither` | Goals are cleared, but its side heads still pick targets and shoot |
| Goal-driven templates | Goals are cleared. What a species does outside its goals stays, such as an enderman's or blaze's own step |

For a mob that does only what your goals say, start from one of the three `horizon:*` templates.

## Example entity type JSON

Place under `data/<mod_id>/horizon/entity_type/<name>.json`:

```json
{
  "template": "horizon:mob",
  "width": 0.6,
  "height": 1.8,
  "attributes": {
    "minecraft:max_health": 20.0,
    "minecraft:movement_speed": 0.25
  }
}
```

## How it works internally

1. `crates/horizon-mod-package/src/content.rs` adds `horizon:mob`, `horizon:flying_mob`, `horizon:swimming_mob`, and `minecraft:dolphin` to `ENTITY_TEMPLATES` and `LIVING_TEMPLATES`.
2. `crates/horizon-mod-package/src/content/entity_type.rs` maps each blank template to its vanilla `backing_template()` and sets `is_blank_ai() == true`.
3. `crates/horizon-client/src/mod_content.rs`, `mod_content/entity_sounds.rs`, and `game/modding/mods/mod.rs` pass `backing_template()` to vanilla lookup/tracking tables while emitting `"blank_ai": true` in the mod entity row.
4. `crates/horizon-client/src/mobs.rs` records blank-AI IDs in a `BLANK_AI_TYPES` side table (keeping `MobType`'s struct layout unchanged to minimize upstream merge conflicts) and clears `mob.ai.goals` and `mob.ai.targets` in `Mob::with_random` immediately before `part_goals::attach(&mut mob)`.

## Verification

```sh
cargo test -p horizon-mod-package content::entity_type
```
