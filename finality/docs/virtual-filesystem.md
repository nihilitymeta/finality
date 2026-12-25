# Virtual filesystem foundation

`finality-vfs` provides independent in-memory virtual file namespaces and a
versioned binary snapshot API. The crate itself knows nothing of the game, Lua,
players or permissions, and never uses host paths. [Computers](computers.md)
use it for their disks, which [volumes](vfs-volumes.md) store in the world.
Any other embedding application must assign and authorize namespaces and store
snapshots atomically itself; separate instances do not share state. Snapshot bytes may be
untrusted and are checked on load. Unsupported versions are rejected rather
than silently interpreted. Version 1 uses `FVFS`, a little-endian u16 version
and file count, followed by entries containing a u16 path length, UTF-8 path,
u32 content length and bytes. Snapshots have no integrity/authentication or
crash-durability guarantees of their own.

Paths are absolute virtual UTF-8 paths. Empty components, `.` and `..`,
backslashes and control characters are rejected. Writing a
file makes the directories above it. Such an implicit directory goes with its
last file; one made with `mkdir` stays until `rmdir`.
Operations are bounded by the crate's public limits and failed writes do not
change state. Listing returns sorted immediate child names. Contents are opaque
bytes. No API interprets a virtual path as a host path.

A file used as an ancestor produces `NotDirectory` for read, write, remove and
list. Path comparisons are exact UTF-8 byte comparisons: Unicode is not
normalized, and visually confusable names can be distinct. Consumers displaying
names should take care to distinguish or flag confusables. Noncanonical input
paths (such as repeated separators, `.` or `..`) are rejected rather than
normalized. Snapshot entries need not be sorted on input; encoding produces a
canonical sorted order.

Snapshots with directories made by `mkdir` use format version 2; version 1 is still read, and still written when there are none.
