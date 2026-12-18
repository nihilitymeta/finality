# `finality-ui` (`egui` Overlay & Dev Tools)

`crates/finality-ui/` is Finality's standalone **`egui`** shell for developer tools and complex in-game/multiplayer UIs. It has **no dependency on `finality-lua`**.

## Stack & renderer

- `egui 0.38.1` + `egui-winit 0.38.1` (matches Horizon's `winit 0.30.13`).
- Custom self-contained `wgpu 31.0.1` painter (`src/painter.rs`) because `egui-wgpu 0.38.1` targets `wgpu 30.0`. This also avoids major-version lockstep lag during Horizon upstream syncs.
- Drawn directly onto Horizon's non-sRGB swapchain view immediately before submission/present (after world rendering, shaders, HDR tone mapping, and vanilla HUD) via `Renderer::render_with_overlay` in `crates/horizon-client-render/src/gfx.rs`.

## `/data` NBT Inspector

Collapsible, searchable recursive viewer/editor for `horizon_core::nbt::Tag` (`src/nbt_tree.rs`):
- Highlights and auto-expands `finality_lua:state`, `finality`, and `attachments`.
- Filter box for keys/values, **Copy** path buttons, **Auto** refresh, and inline editing for primitive values (`Byte`, `Short`, `Int`, `Long`, `Float`, `Double`, `String`) applied through `NbtPath::set` + `Game::set_data_of`.

## Controls & commands

| Action | Usage |
| --- | --- |
| Open on crosshair target / toggle | `/inspect` |
| Inspect entity by ID | `/inspect entity <id>` |
| Inspect block entity | `/inspect block <x> <y> <z>` |
| Inspect command storage | `/inspect storage <id>` |
| Toggle mouse focus | `/inspect focus` or rebindable key **`key.finality.ui_focus`** (default **F8**, Controls -> Key Binds -> Miscellaneous, persisted in `horizon-extras.txt` as `finalityUiFocusKey`) |
| Close | `/inspect close` (or window `X` button) |

### Test mod: Inspector Stick

See [`finality/examples/inspector_stick/`](../examples/inspector_stick/README.md) — adds `finality_inspector_stick:inspector_stick`. Right-clicking any entity opens the inspector panel for it via the optional `horizon.inspect_entity` bridge registered in `crates/horizon-game/src/lib.rs`.

## Architecture for future complex UIs

- Keep `finality-ui` decoupled from `finality-lua`.
- For multiplayer UIs, validate mutations server-side and pass snapshots/actions over Horizon's mod payload channel (`crates/horizon-mod-api/src/parts/payloads/`).

## Generic declarative panel schema (`src/panels.rs`)

Any Rust subsystem or headless scripting runtime (`finality-lua` via JSON callbacks wired once in `crates/horizon-game/src/lib.rs`) can declare floating windows or docked corner overlays without hardcoding mod concepts in `finality-ui`:

- **Layouts:** `heading`, `text`, `separator`, `row`, `section` (collapsible), `stat_grid`, `button_grid`
- **Widgets:** `button`, `checkbox`, `slider` (with `{value}` `command_template`), `number_input`, `text_input` (with `{value}` `command_template`), `progress_bar`, `table` (filterable with per-row action buttons)
- **Docking:** `docked = "top_left" | "top_right" | "bottom_left" | "bottom_right"` for compact HUD overlays, or floating resizable windows when omitted.
- **Example usage:** `horizon-parasite-mod` (`luau-port`, `scripts/finality/ui.lua`) defines 4 panels via `/finality ui [list|hud|tune|spawner|all]`: **Tracked Mobs**, **Live Watch HUD**, **Mob Tuning**, and **Test Spawner**.
