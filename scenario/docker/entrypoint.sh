#!/bin/sh
# Pair, then watch. Retries until the server is up. The code is the server's --pair-code.
set -eu
home=${HOME:-/home/tony}
user=${USER:-tony}
sync=${SINKD_SYNC:-$home/sync}
state=${SINKD_STATE:-/var/lib/sinkd}
run=${SINKD_RUN:-/run/sinkd}
mkdir -p "$state" "$run" "$sync"
i=0
fp=""
while [ -z "$fp" ] && [ "$i" -lt 60 ]; do
    fp=$(cat /hub-state/fingerprint 2>/dev/null || true)
    i=$((i + 1))
    sleep 0.5
done
i=0
while ! sinkd --state-dir "$state" pair server --code "${SINKD_CODE:-424242}" --pair-port 7449 --user "$user" --fingerprint "$fp"; do
    i=$((i + 1))
    if [ "$i" -gt 60 ]; then
        echo "pair failed" >&2
        exit 1
    fi
    sleep 0.5
done
mkdir -p "$home/.config/sinkd"
if ! grep -q "$sync" "$home/.config/sinkd/client.toml" 2>/dev/null; then
    printf '\n[[anchors]]\npath = "%s"\n' "$sync" >> "$home/.config/sinkd/client.toml"
fi
if [ -n "${SINKD_ENCRYPT:-}" ]; then
    cfg="$home/.config/sinkd/client.toml"
    if ! grep -q '^encryption = true' "$cfg" 2>/dev/null; then
        printf 'encryption = true\n' | cat - "$cfg" > "$cfg.tmp"
        mv "$cfg.tmp" "$cfg"
    fi
fi
exec sinkd --state-dir "$state" --runtime-dir "$run" --server server
