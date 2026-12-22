# Native computer-block fixture (development only)

Build `horizon-game` with `--features dev-computer-fixture`. This adds the
built-in `finality_lua:dev_computer` block and a native block entity; no external
mod or script is installed. Place it with `/setblock ~ ~ ~ finality_lua:dev_computer`.
On its first server tick it creates the fixed VFS in memory and logs its fixed
`/hello.txt` contents with the prefix `[dev computer]`. A small persisted block
entity attachment selects the one compiled-in volume; other selector values are
rejected. The block entity's data records that the read was logged.

This is only an in-game wiring fixture: it has no user interface, worker,
player-selected paths or volumes, write operations, or host filesystem access.
The fixed in-memory volume is **not** a `VolumeStore` volume and does not test
world-scoped volume persistence or ownership, including copying or destruction.
No guarantee is made about the behavior of copied block-entity data.
