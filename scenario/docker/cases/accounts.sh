echo "sam cannot see tony's folder"
compose --profile sam up -d sam
wait_log sam "watching"
compose exec -T alice sh -c 'echo tony-secret > /home/tony/sync/owned.txt'
wait_has server owned.txt /data tony-secret
compose exec -T sam sh -c 'echo sam-only > /home/sam/sync/sam-only.txt'
wait_has server sam-only.txt /data sam-only
assert_absent alice sam-only.txt /home/tony/sync
compose exec -T sam sinkd --state-dir /var/lib/sinkd ls > /tmp/sinkd-sam-ls.txt
if grep -q '/home/tony' /tmp/sinkd-sam-ls.txt; then
    echo "sam listed tony's folder" >&2
    exit 1
fi
rm -f /tmp/sinkd-sam-ls.txt
curl -sf -c /tmp/sinkd-sam.cookie -H 'content-type: application/json' \
    -d '{"user":"sam","password":"password1"}' http://127.0.0.1:17450/api/login >/dev/null
curl -sf -b /tmp/sinkd-sam.cookie http://127.0.0.1:17450/api/home | grep -q '/home/sam/sync'
key=$(curl -sf -b /tmp/sinkd-sam.cookie http://127.0.0.1:17450/api/home \
    | python3 -c 'import json,sys; print(next(a["key"] for a in json.load(sys.stdin)["anchors"] if a["path"].endswith("/sync")))')
curl -sf -b /tmp/sinkd-sam.cookie "http://127.0.0.1:17450/api/files?path=$key" | grep -q sam-only.txt
if curl -sf -b /tmp/sinkd-sam.cookie "http://127.0.0.1:17450/api/files?path=tony/sync" >/dev/null; then
    echo "sam opened tony's files" >&2
    exit 1
fi
if curl -sf -b /tmp/sinkd-sam.cookie http://127.0.0.1:17450/api/dashboard >/dev/null; then
    echo "sam opened the dashboard" >&2
    exit 1
fi
rm -f /tmp/sinkd-sam.cookie
