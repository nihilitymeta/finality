#!/bin/sh
# Collects a built game, its resources and the window mod in one folder that runs the demo:
#   bundle.sh FOLDER RESOURCES [BUILD]
# RESOURCES: what horizon-prepare made. BUILD: where horizon-client and horizon-ctl are.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
out=$1 resources=$(cd "$2" && pwd)
build=${3:-${CARGO_TARGET_DIR:-$here/../../../../target}/fast}
mkdir -p "$out/bin" "$out/lib" "$out/game/horizon-mods"
cp -L "$build/horizon-client" "$build/horizon-ctl" "$(command -v xdotool)" "$out/bin/"
# So that xdotool need not be installed where the demo runs.
ldd "$out/bin/xdotool" | awk '/libxdo|libXtst|libXinerama|libxkbcommon/ { print $3 }' | xargs -I{} cp -L {} "$out/lib/"
cp "$here/demo.py" "$here/watch.sh" "$here/play.sh" "$out/"
rm -rf "$out/game/horizon-mods/finality_terminal_dev"
cp -r "$here/../../terminal_dev" "$out/game/horizon-mods/finality_terminal_dev"
echo mod.finality_terminal_dev:true > "$out/game/horizon-mods.txt"
[ -e "$out/game/options.txt" ] || printf 'tutorialStep:none\nsoundCategory_music:0.0\n' > "$out/game/options.txt"
[ -e "$out/resources" ] || ln -s "$resources" "$out/resources"
