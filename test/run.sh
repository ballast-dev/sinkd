#!/bin/bash
# The cases that need containers: a packet capture and a real sshd.
# Everything else is in scenario/src/cases (`just test bins`).
#   bash run.sh           # every case
#   bash run.sh ssh       # named cases
set -euo pipefail
cd "$(dirname "$0")"
# shellcheck source=lib.sh
source ./lib.sh

bash ./prep-bins.sh

cleanup() {
    status=$?
    if [[ "$status" -ne 0 ]]; then
        compose logs || true
    fi
    compose down -v || true
    exit "$status"
}
trap cleanup EXIT

cases=("$@")
if [[ ${#cases[@]} -eq 0 ]]; then
    cases=(encrypt ssh)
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
