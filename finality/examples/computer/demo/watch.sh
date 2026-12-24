#!/bin/bash
# Plays the /recover test in a window of its own; your keyboard and mouse stay yours.
# ./watch.sh          runs once and closes
# PACE=2 ./watch.sh   slower
cd "$(dirname "$(readlink -f "$0")")"
export XDG_RUNTIME_DIR=${XDG_RUNTIME_DIR:-/run/user/$(id -u)} WAYLAND_DISPLAY=${WAYLAND_DISPLAY:-wayland-0}
n=20; while [ -e /tmp/.X11-unix/X$n ]; do n=$((n+1)); done
Xwayland :$n -geometry 1280x720 -decorate $XWAYLAND_EXTRA >xwayland.log 2>&1 & x=$!
trap 'kill $x 2>/dev/null' EXIT
for i in $(seq 50); do [ -e /tmp/.X11-unix/X$n ] && break; sleep .1; done
DISPLAY=:$n WAYLAND_DISPLAY= python3 demo.py "$@"
