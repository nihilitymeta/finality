# Local navigation queries

`finality-nav` searches directed, weighted edges supplied by Horizon. `Finder` owns the temporary native node IDs. The search returns settled nodes in increasing travel cost, then the adapter converts those IDs to block coordinates before dropping the finder. The Luau userdata owns only the result; it cannot read the world again. A cover query reuses that same node set, shortlists a bounded subset in `finality-nav`, and lets the goal backend raycast each candidate once before the userdata is returned. Unknown or unloaded cells stay distinct from confirmed cover. See [the scripting guide](scripting.md#reachable-destinations) for the API.

The engine still uses its existing A* search when a script submits a movement command. This first milestone does not cache across mobs or ticks. Shared fields will require reverse edges (a drop can be one-way), compatible movement profiles and invalidation when blocks change.

## Reproduce the tests with rootless Podman

From the repository root, use a private cache outside the checkout. For the last two tests put a **copy** of the prepared Horizon 26.4.1 resource directory at `$cache/prepared` (the directory containing `block-behaviours.json`). No launcher profile or account files are needed.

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

Reference run: Ryzen 7 7800X3D, Rust 1.100.1, rootless Podman, prepared 26.3 resources. Median milliseconds per **batch** after five warmups, 41 samples. The final column shows the 95th percentile for 100 mobs.

| Workload | 1 | 10 | 50 | 100 | 100 p95 |
| --- | ---: | ---: | ---: | ---: | ---: |
| Empty Luau goal, flat | 0.007 | 0.058 | 0.301 | 0.605 | 0.620 |
| Shared target, flat | 0.012 | 0.116 | 0.604 | 1.213 | 1.233 |
| Shared target, one-block gate | 0.012 | 0.121 | 0.627 | 1.261 | 1.276 |
| Shared target, sealed wall | 0.033 | 0.336 | 1.842 | 3.644 | 3.680 |
| Weighted wander, cost 7, flat | 0.078 | 0.840 | 4.232 | 8.565 | 8.669 |
| Weighted wander, cost 12, flat | 0.205 | 2.311 | 11.578 | 23.118 | 23.336 |
| Weighted wander, cost 12, gate | 0.182 | 2.053 | 10.336 | 20.728 | 20.794 |

The fixture places stationary cows across a 10×10 grid on a 64×64 stone floor. It times sequential goal callbacks and path creation, clearing prior paths before timing. Pursuit uses independent A* searches to the same point 5–14 blocks east. All 4,100 requests in the 100-mob gate case produced paths reaching the target tolerance; sealing the gate produced 4,100 partial paths. The test checks generated paths for wall crossings. It does not simulate physical arrivals, crowd collisions, moving targets, normal world ticks or a populated server's entity snapshots.

### Cover query load

Run the same gate fixture with 100 and 500 stationary cows. Each animal does one
reachable scan and at most eight cover rays:

```sh
nav cargo test --locked --profile fast -p horizon-client --lib finality_cover_load -- --ignored --nocapture
```

`NAV,gate,cover8,...` rows include the actual ray count, confirmed-cover count
and truncated-scan count. This measures the Rust scan/shortlist/ray path, not
movement or a full server tick.

On flat terrain the native scan alone took 7.25 ms for 100 cost-7 searches (141 nodes each), 20.72 ms at cost 12 (409 nodes each), and 54.29 ms at cost 24 (all 100 searches truncated at 1,024 nodes). Larger budgets can exhaust a 50 ms tick before scoring or movement.

For `stagger12`, every goal still runs, but only mobs with `(mob.id + horizon.game_time()) % 20 == 0` make decisions. After one warmup cycle, 100 batches of five decisions measured 1.75 ms median / 1.78 ms p95 on flat terrain and 1.61 / 1.75 ms at the gate. Each cow makes one decision per 20 calls. This spreads work and reduces peak cost; it does not accelerate a single query. For infrequent goal callbacks, schedule a per-mob next-due time instead of assuming every tick is observed.

Start with staggered local queries and direct A* for known targets. Compare future shared routing against the pursuit rows using the same terrain and group sizes. Include field construction and invalidation costs, and test longer routes before deciding where to switch algorithms.

### Optimization follow-up

Same fixture and machine, fresh baseline at `448b675` and two runs with indexed
node costs and one evaluation per weighted candidate. Median ms per 100 mobs:

| Case | Before | After | Repeat |
| --- | ---: | ---: | ---: |
| Flat scan, cost 12 | 20.62 | 18.98 | 18.82 |
| Flat scan, cost 24 | 54.06 | 47.97 | 47.67 |
| Flat wander, cost 7 | 8.54 | 7.91 | 7.74 |
| Flat wander, cost 12 | 23.02 | 21.08 | 20.83 |
| Gate wander, cost 12 | 20.58 | 18.62 | 18.70 |
| Staggered flat wander, cost 12 | 1.77 | 1.63 | 1.62 |

The cost-24 scans still all hit the node cap. Thread-local search buffer
reuse gave inconsistent timings in separate comparisons and was removed.
These timings exclude the [herding example](../examples/herding/README.md)
and its observation gathering. Profile populated entity snapshots before
extrapolating these numbers to a herd that evaluates social relationships.
