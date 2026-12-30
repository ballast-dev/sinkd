# Shared helpers for the Alpine compose suite.
compose() { docker compose "$@"; }

wait_log() {
    local svc=$1 needle=$2 since=${3:-}
    local i args=()
    if [[ -n "$since" ]]; then
        args+=(--since "$since")
    fi
    for i in $(seq 1 60); do
        if compose logs ${args[@]+"${args[@]}"} "$svc" > /tmp/sinkd-wait-log.txt 2>&1 \
            && grep -q "$needle" /tmp/sinkd-wait-log.txt; then
            return 0
        fi
        sleep 0.5
    done
    echo "timed out waiting for '$needle' on $svc" >&2
    exit 1
}

wait_has() {
    local svc=$1 name=$2 root=$3 needle=$4 tries=${5:-40}
    local i
    for i in $(seq 1 "$tries"); do
        if compose exec -T -e NAME="$name" -e ROOT="$root" -e NEEDLE="$needle" "$svc" \
            sh -c 'find "$ROOT" -name "$NAME" -type f -exec grep -F -l -- "$NEEDLE" {} + 2>/dev/null | grep -q .'; then
            return 0
        fi
        sleep 0.5
    done
    echo "timed out waiting for $root/$name containing '$needle' on $svc" >&2
    exit 1
}

wait_gone() {
    local svc=$1 name=$2 root=$3
    local i
    for i in $(seq 1 40); do
        if compose exec -T -e NAME="$name" -e ROOT="$root" "$svc" \
            sh -c 'test -z "$(find "$ROOT" -name "$NAME" -type f | head -n1)"'; then
            return 0
        fi
        sleep 0.5
    done
    echo "timed out waiting for $name to leave $root on $svc" >&2
    exit 1
}

assert_absent() {
    local svc=$1 name=$2 root=$3
    if compose exec -T -e NAME="$name" -e ROOT="$root" "$svc" \
        sh -c 'test -n "$(find "$ROOT" -name "$NAME" -type f | head -n1)"'; then
        echo "$name should not be under $root on $svc" >&2
        exit 1
    fi
}

fingerprint() {
    compose exec -T server cat /var/lib/sinkd-srv/fingerprint | tr -d '\n'
}
