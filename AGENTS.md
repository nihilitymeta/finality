# Finality — Agent Instructions

This repository is **Finality**, a standalone private engine repo based on [`horizon-rust/horizon`](https://github.com/horizon-rust/horizon) (current upstream base tracked in [`finality/UPSTREAM.md`](finality/UPSTREAM.md)).

`CLAUDE.md` is a symlink to this file.

## Which docs to trust

- **Authoritative Finality docs (read and update these):**
  - `finality/UPSTREAM.md` — upstream base commit, list of modified upstream files, sync checklist
  - `finality/docs/` — Finality-specific features (`lua-api.md`, `mob-templates.md`, etc.)
  - `crates/horizon-ai-lua/types.luau` — single source of truth for the Luau scripting API
- **Upstream Horizon reference only (do NOT edit; ignore its workflow rules):**
  - `docs/`, `CONTRIBUTING.md`, `GOVERNANCE.md`, `ROADMAP.md`, `README.md`, `finality/UPSTREAM_AGENTS.md`
  - Technical docs in `docs/` (e.g. `docs/architecture.md`, `docs/layers.md`, `docs/forking.md`) are useful read-only references for vanilla/Horizon internals.
  - **Ignore** upstream contributor/process rules in `finality/UPSTREAM_AGENTS.md` and `CONTRIBUTING.md`: do **not** run `/claim` on upstream issues, do **not** target `horizon-rust/horizon` with PRs or issues, and do **not** follow upstream council/release-label/`🤖 Agent:` conventions unless explicitly asked.

## Architecture rules

- **Isolate new features** in dedicated crates (e.g. `crates/horizon-ai-lua/`, future UI crates) rather than spreading logic through upstream crates.
- **Minimize upstream diffs:** keep edits to existing Horizon files as small and self-contained as possible, and record every touched upstream file in `finality/UPSTREAM.md`.
- **Keep Luau types in sync:** whenever you change globals, `mob:*` methods, events, or return shapes in `crates/horizon-ai-lua/`, update `crates/horizon-ai-lua/types.luau` and `finality/docs/lua-api.md` in the same commit.
- **Never commit game assets or build artifacts:** no Mojang jars, prepared resources, `.local/`, `target/`, or `test-server*` directories.
- **Microsoft sign-in:** never reuse Horizon's `HORIZON_MSA_CLIENT_ID` (see `docs/forking.md`).

## Verification commands

Run targeted checks while iterating, and the full relevant set before finishing a task:

```sh
cargo test -p horizon-ai-lua
cargo test -p horizon-mod-package content::entity_type
cargo build --profile fast -p horizon-game
```

Live dedicated server check (inside the dev environment with prepared 26.3 resources):

```sh
./target/fast/horizon-client --dedicated --nogui --port 25599 --resources <prepared-dir>
```

Do not poll builds in loops or grab the user's display unnecessarily (prefer `--dedicated --nogui` or `--offscreen`).

## Testing notes

- Prefer testing observable behavior (unit tests in `crates/horizon-ai-lua/tests/` and live `--dedicated --nogui` runs) over mocking internals.
- Keep `Cargo.lock` clean; resolve sync conflicts by taking upstream's `Cargo.lock` and regenerating with Cargo.
