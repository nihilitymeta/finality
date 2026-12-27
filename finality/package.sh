#!/usr/bin/env bash
# Puts a whole Finality build into the folder OUT: the programs in PROGRAMS (horizon-client, horizon-ctl,
# horizon-prepare, horizon-server) and all the game files a launcher needs beside them, so that it installs without a
# base from upstream. Run it from the checkout the programs were built from.
#
#   finality/package.sh PROGRAMS OUT
#
# Needs the Rust toolchain with rust-src and the target wasm32-unknown-unknown.
set -euo pipefail
programs=$1 out=$2
cd "$(dirname "$0")/.."
exe=
[[ -f "$programs/horizon-client.exe" ]] && exe=.exe
python=$(command -v python3 || command -v python)

# The exporters read Minecraft's own data when a player's resources are prepared. They are compiled here, as players
# have no Java compiler. After a change to their sources: see finality/docs/installing.md, "Publishing a release".
rm -rf exporters
tar xzf finality/exporters.tar.gz
"$python" finality/check_exporters.py exporters

cargo run --locked -p cargo-horizon-mod -- wasm-std "$programs/horizon-wasm-std.wasm"
cargo run --locked -p xtask -- package "$programs/horizon-client$exe" "$out"
# What DirectX 12 compiles shaders with on integrated GPUs.
[[ -z "$exe" ]] || "$python" tools/ci/fetch_dxc.py "$out"
name=$(basename "$out")
printf 'Finality game build (unsigned), commit %s.\nImport it: horizon-launcher import-build --trust-unsigned %s%s\n' \
  "$(git rev-parse HEAD)" "$name" "$([[ -n "$exe" ]] && echo .zip || echo .tar.gz)" > "$out/README.txt"
