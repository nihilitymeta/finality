# Finality Inspector Stick (Test Mod)

Adds `finality_inspector_stick:inspector_stick`. Right-click any entity while holding it to open the Finality `egui` NBT inspector for that entity.

## Usage
1. Copy this folder into `<game-dir>/horizon-mods/finality_inspector_stick/` (and enable it in `horizon-mods.txt`).
2. In game: `/give @s finality_inspector_stick:inspector_stick`
3. Right-click any entity to open the inspector panel.
4. Press the rebindable **Toggle Inspector Mouse Focus** key (default **F8**, under Controls -> Key Binds -> Miscellaneous) to attach/detach mouse input between the UI window and game camera.

You can also open the panel without the stick using `/inspect`, `/inspect entity <id>`, `/inspect block <x> <y> <z>`, `/inspect storage <id>`, `/inspect focus`, or `/inspect close`.
