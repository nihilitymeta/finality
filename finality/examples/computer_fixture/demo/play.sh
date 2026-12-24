#!/bin/bash
# The same build to play yourself, as an ordinary window. Its worlds stay in this folder.
cd "$(dirname "$(readlink -f "$0")")"
exec bin/horizon-client --resources "$PWD/resources" --game-dir "$PWD/game" --home "$PWD/home" "$@"
