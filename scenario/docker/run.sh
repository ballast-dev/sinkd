#!/bin/bash
# Sync checks against the Alpine containers. Build the image first (just docker build).
#   bash run.sh           # every case
#   bash run.sh sync cli  # named cases
set -euo pipefail
cd "$(dirname "$0")"
# shellcheck source=lib.sh
source ./lib.sh

cleanup() {
    status=$?
    if [[ "$status" -ne 0 ]]; then
        compose --profile carol --profile laptop --profile sam logs || true
    fi
    compose --profile carol --profile laptop --profile sam down -v || true
    exit "$status"
}
trap cleanup EXIT

cases=("$@")
if [[ ${#cases[@]} -eq 0 ]]; then
    cases=(pair sync admin homes accounts cli wipe encrypt ssh)
fi

compose up -d --build server alice bob
wait_log server "zenoh tls"
wait_log alice "watching"
wait_log bob "watching"

for case in "${cases[@]}"; do
    file="./cases/${case}.sh"
    if [[ ! -f "$file" ]]; then
        echo "unknown case $case" >&2
        exit 1
    fi
    # shellcheck source=/dev/null
    source "$file"
done

echo "scenarios passed"
