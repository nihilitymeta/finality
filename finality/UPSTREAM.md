# Upstream Sync Tracking (`horizon-rust/horizon`)

Finality is a standalone private repo derived from `horizon-rust/horizon`.

- **Current upstream base commit:** `7da7e25` (Minecraft 26.3)
- **Original upstream `AGENTS.md`:** archived at [`UPSTREAM_AGENTS.md`](UPSTREAM_AGENTS.md)
- **Upstream reference docs:** left untouched in `docs/` to avoid merge conflicts during syncs

## Modified upstream files

Keep this table up to date whenever a Finality change edits a file outside `crates/horizon-ai-lua/` or `finality/`.

| File | Why it is modified |
| --- | --- |
| `Cargo.toml` | Adds `crates/horizon-ai-lua` as a workspace member |
| `Cargo.lock` | Lockfile entries for `horizon-ai-lua` dependencies (`mlua`, `luau0-src`, `zip`, etc.) |
| `crates/horizon-mod-host/Cargo.toml` | Adds `horizon-ai-lua` dependency |
| `crates/horizon-mod-host/src/loading.rs` | Registers `horizon_ai_lua` as a built-in mod and calls `horizon_ai_lua::register_packages(...)` with loaded content mod packages |
| `crates/horizon-mod-package/src/content.rs` | Adds `horizon:mob`, `horizon:flying_mob`, `horizon:swimming_mob`, and `minecraft:dolphin` to `ENTITY_TEMPLATES` / `LIVING_TEMPLATES` |
| `crates/horizon-mod-package/src/content/entity_type.rs` | Adds `blank_ai: bool`, `backing_template()`, and `is_blank_ai()` |
| `crates/horizon-client/src/mod_content.rs` | Uses `t.backing_template()` when building `entity_types_json` |
| `crates/horizon-client/src/mod_content/entity_sounds.rs` | Writes `template: t.backing_template()` and `blank_ai: true` (when `t.is_blank_ai()`) in `mod_entity_row` |
| `crates/horizon-client/src/mod_content/entity_sounds_tests.rs` | Adds `blank_ai: false` to two existing struct literals |
| `crates/horizon-client/src/mobs.rs` | Tracks `BLANK_AI_TYPES` in a side table and clears `mob.ai.goals` / `mob.ai.targets` in `Mob::with_random` before `part_goals::attach` |
| `crates/horizon-client/src/game/modding/mods/mod.rs` | Passes `t.backing_template().to_owned()` to `tracking::register_templates` |

New Finality-only paths (not present upstream):
- `crates/horizon-ai-lua/`
- `finality/`
- Root `AGENTS.md` (Finality-owned; replaces upstream `AGENTS.md`, which is archived at `finality/UPSTREAM_AGENTS.md`)

## Sync checklist

When syncing to a newer upstream commit `<new-sha>`:

1. Fetch upstream (with push disabled on the `upstream` remote):
   ```sh
   git remote add upstream https://github.com/horizon-rust/horizon.git   # once
   git remote set-url --push upstream no_push                            # once
   git fetch upstream
   ```
2. Work on a dedicated branch: `git checkout -b sync/horizon-<new-sha>`.
3. Sync using your chosen method:
   - **Shared-history merge (standard):** `git merge upstream/main` (requires having established a shared merge base with upstream once).
   - **Diff re-apply:** `git diff <old-sha> <new-sha> -- . ':!Cargo.lock' ':!AGENTS.md' | git apply --3way`.
4. Keep Finality's `AGENTS.md` (optionally refresh `finality/UPSTREAM_AGENTS.md` if you want the latest upstream copy for reference).
5. Regenerate `Cargo.lock` with Cargo instead of hand-merging it:
   ```sh
   cargo check -p horizon-ai-lua
   ```
6. Check every row in **Modified upstream files** above for renamed/moved hooks or struct changes.
7. Run verification:
   ```sh
   cargo test -p horizon-ai-lua
   cargo test -p horizon-mod-package content::entity_type
   cargo build --profile fast -p horizon-game
   ```
8. Update **Current upstream base commit** at the top of this file and run a quick `--dedicated --nogui` smoke test with your mod (including `/ai_reload` and mob goal execution).
