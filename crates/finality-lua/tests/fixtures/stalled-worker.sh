#!/bin/sh
# Absolute path avoids dependence on the test runner's PATH.
echo $$ > "${TMPDIR:-/tmp}/finality-stalled-worker-$PPID.pid"
exec /bin/sleep 30
