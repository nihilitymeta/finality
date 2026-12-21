# Finality — Agent Instructions

This repository is **Finality**, a standalone private engine repo (`whos-carmen/finality`, `isFork: false`) based on [`horizon-rust/horizon`](https://github.com/horizon-rust/horizon) (current upstream base tracked in [`finality/UPSTREAM.md`](finality/UPSTREAM.md)).

Finality extends Horizon with:
- **`crates/finality-lua/`** — headless sandboxed Luau scripting runtime (hot-reloadable mob AI goals, senses, events, commands, native NBT state, optional `horizon.inspect_entity` and `horizon.panel.*` bridges)
- **`crates/finality-ui/`** — standalone `egui` overlay, dev tools (`/inspect` NBT inspector), and a generic mod-agnostic declarative panel schema (`src/panels.rs`) for floating windows and docked HUD overlays (independent of Lua)
- **Blank-AI mob templates** — `horizon:mob`, `horizon:flying_mob`, `horizon:swimming_mob`

`CLAUDE.md` is a symlink to this file.

## Related mod repository

- Active consumer mod: **`nihilitymeta/horizon-parasite-mod`**, branch **`luau-port`**.
- **Never push to `main`** on `nihilitymeta/horizon-parasite-mod` — keep all Finality port work on `luau-port`.

## Which docs to trust

- **Authoritative Finality docs (read and update these):**
  - `finality/UPSTREAM.md` — upstream base commit, list of modified upstream files, sync checklist
  - `finality/docs/` — Finality-owned docs: feature docs (`scripting.md`, `ui-devtools.md`, `mob-templates.md`, `navigation.md`, `perception.md`, `social.md`, `rotation-design.md`) and [`search-tips.md`](finality/docs/search-tips.md) (how to search this repo with `rg` and `git grep`)
  - `finality/examples/` — example/test mods (e.g. `inspector_stick`)
  - `crates/finality-lua/types.luau` — single source of truth for the Luau scripting API
- **Upstream Horizon reference only (do NOT edit; ignore its workflow rules):**
  - `docs/`, `CONTRIBUTING.md`, `GOVERNANCE.md`, `ROADMAP.md`, `README.md`, `finality/UPSTREAM_AGENTS.md`
  - Technical docs in `docs/` (e.g. `docs/architecture.md`, `docs/layers.md`, `docs/forking.md`) are useful read-only references for vanilla/Horizon internals.
  - **Ignore** upstream contributor/process rules in `finality/UPSTREAM_AGENTS.md` and `CONTRIBUTING.md`: do **not** run `/claim` on upstream issues, do **not** target `horizon-rust/horizon` with PRs or issues, and do **not** follow upstream council/release-label/`🤖 Agent:` conventions unless explicitly asked.

## Known deliberate decisions

- **Microsoft auth (MSA) client ID:** intentionally deferred/ignored for now (private project for friends; offline mode works without Horizon's client ID). Do not spend time configuring or blocking on it unless asked.
- **No `egui-wgpu`:** `finality-ui` uses a self-contained `wgpu 31` painter (`src/painter.rs`) because `egui-wgpu 0.38.1` targets `wgpu 30.0`.

## Architecture rules

- **Keep Finality subsystems isolated and decoupled:**
  - `finality-lua` must stay headless (no `egui`, `wgpu`, or `winit` dependency).
  - `finality-ui` must stay independent of `finality-lua` (no `mlua` / Luau dependency).
  - Optional bridges between them (e.g. `horizon.inspect_entity`, `horizon.panel.*` JSON ops/actions) are registered once in `crates/horizon-game/src/lib.rs`.
- **Minimize upstream diffs:** keep edits to existing Horizon files as small and self-contained as possible, and record every touched upstream file in `finality/UPSTREAM.md`.
- **Keep Luau types in sync:** whenever you change globals, `mob:*` methods, events, or return shapes in `crates/finality-lua/`, update `crates/finality-lua/types.luau` and `finality/docs/scripting.md` in the same commit.
- **Never commit game assets or build artifacts:** no Mojang jars, prepared resources, `.local/`, `target/`, or `test-server*` directories.

## Verification commands

```sh
cargo test -p finality-lua
cargo check -p finality-ui
cargo test -p horizon-client-input keybinds
cargo test -p horizon-mod-package content::entity_type
cargo build --profile fast -p horizon-game
```

Live dedicated server check (with prepared 26.3 resources):

```sh
./target/fast/horizon-client --dedicated --nogui --port 25599 --resources <prepared-dir>
```

Do not poll builds in loops or grab the user's display unnecessarily (prefer `--dedicated --nogui` or `--offscreen`).

## Testing notes

- Prefer testing observable behavior (unit tests and live `--dedicated --nogui` runs) over mocking internals.
- Sync upstream via `git merge upstream/main` on a `sync/horizon-<sha>` branch; regenerate `Cargo.lock` with Cargo instead of hand-merging it.
