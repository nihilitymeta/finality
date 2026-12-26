# Local navigation queries

`finality-nav` searches directed, weighted edges supplied by Horizon. `Finder` owns the temporary native node IDs. The search returns settled nodes in increasing travel cost, then the adapter converts those IDs to block coordinates before dropping the finder. The Luau userdata owns only the result; it cannot read the world again. A cover query reuses that same node set, shortlists a bounded subset in `finality-nav`, and lets the goal backend raycast each candidate once before the userdata is returned. Unknown or unloaded cells stay distinct from confirmed cover. See [the scripting guide](scripting.md#reachable-destinations) for the API.

The engine still uses its existing A* search when a script submits a movement command. This first milestone does not cache across mobs or ticks. Shared fields will require reverse edges (a drop can be one-way), compatible movement profiles and invalidation when blocks change.

## Reproduce the tests with rootless Podman

From the repository root, use a private cache outside the checkout. For the last two tests put a **copy** of the prepared resources at `$cache/prepared`: the directory containing `block-behaviours.json`, which the launcher makes in its data folder at `versions/<build>/.local/horizon-client/<Minecraft version>`. No launcher profile or account files are needed.

```bash
cache="$HOME/.cache/finality-nav"
mkdir -p "$cache"
podman build -t finality-nav -f finality/Containerfile finality/docs
nav() {
    podman run --rm -v "$PWD:/src:z" -v "$cache:/work:z" \
        -e CARGO_BUILD_JOBS=9 -e RUSTFLAGS=-Zthreads=4 \
        localhost/finality-nav "$@"
}
nav cargo test --locked -p finality-nav -p finality-lua
nav cargo build --locked -p horizon-game
nav cargo test --locked -p horizon-client-lib --lib finality_reachable_area -- --ignored
nav cargo test --locked -p horizon-client --lib finality_luau_goal -- --ignored
```

The first resource test builds a stone step and a wall in a test world and compares walking with flying. The second loads a temporary Luau goal in Horizon's integrated server fixture and checks the native path selected for a cow. It also probes the wall's cover evidence and rejects the unreachable far side. Separate cover tests exercise open ground, a wall and gate, glass, unloaded chunks, and a Luau goal navigating to a reachable occluded cell. None of them opens a window or touches a saved world.

## Group benchmark

Use the `nav` helper above. Run without other builds competing for CPU. Lines starting with `NAV,` contain CSV data, including sample count, mean, median, p95, maximum, and either node counts or path results.

```bash
nav cargo test --locked --profile fast -p horizon-client --lib finality_navigation_groups -- --ignored --nocapture
```

The fixture places stationary cows across a 10×10 grid on a 64×64 stone floor. It times sequential goal callbacks and path creation, clearing prior paths before timing. Pursuit uses independent A* searches to the same point 5–14 blocks east. The test checks generated paths for wall crossings. It does not simulate physical arrivals, crowd collisions, moving targets, normal world ticks or a populated server's entity snapshots.

### Cover query load

Run the same gate fixture with 100 and 500 stationary cows. Each animal does one
reachable scan and at most eight cover rays:

```sh
nav cargo test --locked --profile fast -p horizon-client --lib finality_cover_load -- --ignored --nocapture
```

`NAV,gate,cover8,...` rows include the actual ray count, confirmed-cover count
and truncated-scan count. This measures the Rust scan/shortlist/ray path, not
movement or a full server tick.

Keep budgets small: a large one reaches the 1,024-node limit, and many such scans in one tick can use up its 50 ms before any scoring or movement.

In the `stagger12` rows of the group benchmark every goal still runs, but only mobs with `(mob.id + horizon.game_time()) % 20 == 0` make decisions, so each makes one per 20 calls. This spreads work and reduces peak cost; it does not accelerate a single query. For infrequent goal callbacks, schedule a per-mob next-due time instead of assuming every tick is observed.

Start with staggered local queries and direct A* for known targets. Compare future shared routing against the pursuit rows using the same terrain and group sizes. Include field construction and invalidation costs, and test longer routes before deciding where to switch algorithms.

The timings exclude the [herding example](../examples/herding/README.md)
and its observation gathering. Profile populated entity snapshots before
extrapolating them to a herd that evaluates social relationships.
