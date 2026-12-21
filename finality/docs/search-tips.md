# Searching the repo

The workspace has over 100 crates plus Python, Java, JSON, Markdown and shader files. An unscoped `rg` returns mostly unrelated hits. These habits keep results small and relevant.

Required: `rg` (ripgrep) and `git`. Optional: `fd`, `ast-grep`. Neither optional tool is installed in the cloud container.

## 1. Search Finality code first

```sh
rg -t rust -l 'pattern' crates/finality-*/ finality/
```

The glob `crates/finality-*/` picks up new Finality crates automatically. It currently matches `finality-lua`, `finality-nav` and `finality-ui`.

- Luau files: `rg`'s built-in `lua` type matches `*.lua` only, so `-t lua` misses `.luau`. Use `-g '*.luau'`, or `-g '*.{rs,luau}'` for both.
- Upstream integration points: read the "Modified upstream files" table in [`UPSTREAM.md`](../UPSTREAM.md) instead of searching. It lists every upstream file Finality edits and why.

## 2. Narrow before widening

When you search all of `crates/`, filter by file type:

- Rust: `-t rust`
- Luau and Rust together: `-g '*.{rs,luau}'`
- Shaders or config: `-g '*.wgsl'`, `-g '*.toml'`
- Skip tests when tracing production code: `-g '!**/tests/**' -g '!**/*_tests.rs' -g '!**/*_test.rs'`

The repo's [`.rgignore`](../../.rgignore) hides these from `rg` when you search from the repo root:

- `third_party/`, `benchmarks/`, `packaging/`, `extras/`, `launcher/`
- `*.lock` files
- `tools/**/*.txt` and `tools/**/*.tsv` (data corpora)

`docs/` and the rest of `tools/` (Python scripts) are still searched. To search a hidden path, name it: `rg 'pattern' third_party/`. To search everything, add `--no-ignore`.

Only `rg` reads `.rgignore`. `fd` and `git grep` do not.

## 3. Paths first, then lines

```sh
# 1. Which files match?
rg -t rust -l 'reachable_area' crates/

# 2. Which files match most? (top 20)
rg -t rust -c 'reachable_area' crates/ | sort -t: -k2 -rn | head -n 20

# 3. Show matching lines in only those files
rg -t rust -n -m 5 --max-columns 180 --max-columns-preview 'reachable_area' crates/finality-lua/
```

`-m 5` stops after 5 matches per file. `--max-columns 180 --max-columns-preview` truncates very long lines, such as generated tables.

Other flags:

| Flag | Use |
| --- | --- |
| `-F` | Literal text, no regex: `rg -F 'horizon.panel.'` |
| `-w` | Whole word only, so `Finder` does not match `FinderBuffers` |
| `-S` | Smart case: case-insensitive unless the pattern has an uppercase letter |
| `-C 3`, `-A 5`, `-B 2` | Context lines, instead of opening the whole file |

## 4. Find definitions and `impl` blocks

Replace `Name` with the identifier.

```sh
# Definitions: fn / struct / enum / trait / type / const / static
rg -t rust -n '^\s*(pub(\([^)]*\))?\s+)?(async\s+)?(unsafe\s+)?(fn|struct|enum|trait|type|const|static)\s+Name\b' crates/

# impl blocks (inherent and trait)
rg -t rust -n '^\s*impl\b.*\bName\b' crates/

# mod and use lines (declarations and re-exports)
rg -t rust -n '^\s*(pub(\([^)]*\))?\s+)?(mod|use)\b.*\bName\b' crates/
```

A name can be defined in more than one crate. Searching `Finder` finds `crates/horizon-client/src/mobs/path.rs`, `crates/horizon-client/src/mobs/monster_brain.rs` and a test helper. Read the paths before opening anything.

## 5. Find files by name

```sh
fd -e rs 'native_goal' crates/          # if fd is installed
rg --files -t rust crates/ | rg -i 'native_goal'
```

## 6. Structural search with `ast-grep` (optional)

Use it when comments, strings or macro calls pollute regex results. Check `command -v ast-grep` first.

```sh
ast-grep -l rust -p 'pub fn $NAME($$$) -> $RET { $$$ }' crates/finality-lua/
ast-grep -l rust -p 'impl $TRAIT for $TYPE { $$$ }' crates/finality-ui/
```

Run it as `ast-grep`, not `sg`. On Linux `sg` can be the system `newgrp` alias.

## 7. Search the upstream base without switching branches

Take the commit from the "Current upstream base commit" line in [`UPSTREAM.md`](../UPSTREAM.md). Finality shares Git history with upstream, so that commit is available locally.

```sh
git grep -n 'struct Finder' <upstream-base> -- crates/horizon-client/src/mobs
```

`git grep` searches tracked files only, so build output and other untracked files never appear. It is also the right choice when you want a strict tracked-files search on the current checkout.
