#!/usr/bin/env bash
# Packages the prebuilt Linux Finality launcher and game binaries as a single-file Flatpak bundle
# targeting org.freedesktop.Platform//26.08 (Debian 13 / modern Linux desktops).
#
#   packaging/flatpak/build.sh LAUNCHER_BIN GAME_TAR_GZ OUTDIR [COMMIT_SHA]
#
# Needs flatpak, flatpak-builder, org.freedesktop.Platform//26.08 and org.freedesktop.Sdk//26.08
# (from Flathub). Validates .desktop and .metainfo.xml when desktop-file-validate / appstreamcli
# are available.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
launcher_bin=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
game_tar=$(cd "$(dirname "$2")" && pwd)/$(basename "$2")
out=$(mkdir -p "$3" && cd "$3" && pwd)
commit=${4:-unknown}

app_id=io.github.whos_carmen.Finality
bundle=finality-linux-x86_64.flatpak

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

stage=$work/stage
mkdir -p "$stage/bin" "$stage/share" "$stage/icons"

cp "$launcher_bin" "$stage/bin/horizon-launcher"
chmod 755 "$stage/bin/horizon-launcher"

game_unpack=$work/game
mkdir -p "$game_unpack"
tar xzf "$game_tar" -C "$game_unpack"
for b in horizon-client horizon-ctl horizon-prepare horizon-server; do
  src=$(find "$game_unpack" -maxdepth 2 -type f -name "$b" | head -n 1)
  [[ -n "$src" ]] || { echo "error: $b not found in $game_tar" >&2; exit 1; }
  cp "$src" "$stage/bin/$b"
  chmod 755 "$stage/bin/$b"
done

cat > "$stage/share/README.txt" <<EOF
Finality Flatpak build for Linux x86_64 (unsigned), commit ${commit}.

After installing upstream Horizon's signed Nightly base in the launcher, import the
bundled Finality game build with:

  flatpak run --command=horizon-launcher ${app_id} \\
    import-build --trust-unsigned /app/share/finality/horizon-finality-client
EOF

cp "$here/${app_id}.desktop" "$stage/${app_id}.desktop"
cp "$here/${app_id}.metainfo.xml" "$stage/${app_id}.metainfo.xml"
cp -R "$here/../icons/hicolor" "$stage/icons/"
cp "$here/${app_id}.yml" "$work/${app_id}.yml"

if command -v desktop-file-validate > /dev/null 2>&1; then
  desktop-file-validate "$stage/${app_id}.desktop"
fi
if command -v appstreamcli > /dev/null 2>&1; then
  appstreamcli validate --no-net --explain "$stage/${app_id}.metainfo.xml"
fi

# Note: keep flatpak-builder state in $work so repeated builds stay clean and self-contained.
flatpak-builder \
  --disable-rofiles-fuse \
  --force-clean \
  --user \
  --state-dir="$work/state" \
  --repo="$work/repo" \
  "$work/build" \
  "$work/${app_id}.yml"

rm -f "$out/$bundle"
flatpak build-bundle \
  --runtime-repo=https://dl.flathub.org/repo/flathub.flatpakrepo \
  "$work/repo" \
  "$out/$bundle" \
  "$app_id"
ls -lh "$out/$bundle"
echo "Packaged $out/$bundle"
