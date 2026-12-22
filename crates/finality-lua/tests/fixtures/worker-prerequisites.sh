#!/bin/sh
# The parent deliberately leaves descriptor 200 inheritable.
[ ! -e /proc/self/fd/200 ] || exit 1
[ -z "${HOME+x}" ] || exit 1
while IFS= read -r line; do
    case "$line" in
        'NoNewPrivs:'*)
            case "$line" in *1) printf C; exit 0;; *) exit 1;; esac ;;
    esac
done < /proc/self/status
exit 1
