echo "admin browse"
compose exec -T alice sh -c 'echo hello > /home/tony/sync/a.txt'
wait_has server a.txt /data hello
curl -sf http://127.0.0.1:17450/ | grep sinkd >/dev/null
curl -sf http://127.0.0.1:17450/api/session | grep '"authed":false' >/dev/null
if curl -sf -o /dev/null http://127.0.0.1:17450/api/dashboard; then
    echo "admin dashboard was open without a session" >&2
    exit 1
fi
curl -sf -c /tmp/sinkd-admin.cookie -H 'content-type: application/json' \
    -d '{"password":"password1"}' http://127.0.0.1:17450/api/login >/dev/null
curl -sf -b /tmp/sinkd-admin.cookie -X POST http://127.0.0.1:17450/api/pair | grep '"code":' >/dev/null
key=$(curl -sf -b /tmp/sinkd-admin.cookie http://127.0.0.1:17450/api/dashboard \
    | python3 -c 'import json,sys; d=json.load(sys.stdin); a=next(a for a in d["anchors"] if a["path"].endswith("/sync")); assert a["syncing"]; assert any(dev.get("host") for dev in d["devices"]); print(a["key"])')
[[ -n "$key" ]]
compose exec -T alice sh -c 'mkdir -p /home/tony/sync/pics && echo pic > /home/tony/sync/pics/note.txt'
wait_has server note.txt /data pic
curl -sf -b /tmp/sinkd-admin.cookie "http://127.0.0.1:17450/api/files?path=$key" | grep a.txt >/dev/null
curl -sf -b /tmp/sinkd-admin.cookie "http://127.0.0.1:17450/api/files?path=$key" | grep pics >/dev/null
curl -sf -b /tmp/sinkd-admin.cookie "http://127.0.0.1:17450/api/files?path=$key/pics" | grep note.txt >/dev/null
curl -sf -b /tmp/sinkd-admin.cookie "http://127.0.0.1:17450/api/files/raw?path=$key/a.txt" | grep hello >/dev/null
compose exec -T alice sh -c 'echo png-preview > /home/tony/sync/shot.png'
wait_has server shot.png /data png-preview
curl -sf -D /tmp/sinkd-preview.hdr -o /tmp/sinkd-preview.png -b /tmp/sinkd-admin.cookie \
    "http://127.0.0.1:17450/api/files/raw?path=$key/shot.png&inline=true"
grep -i 'content-type: image/png' /tmp/sinkd-preview.hdr >/dev/null
if curl -sf -b /tmp/sinkd-admin.cookie \
    "http://127.0.0.1:17450/api/files/raw?path=$key/a.txt&inline=true" >/dev/null; then
    echo "inline preview accepted a text file" >&2
    exit 1
fi
code=$(curl -s -o /tmp/sinkd-del.json -w '%{http_code}' -b /tmp/sinkd-admin.cookie \
    -X DELETE "http://127.0.0.1:17450/api/anchors?key=$key")
[[ "$code" == 400 ]]
grep -q 'still syncing' /tmp/sinkd-del.json
curl -sf -b /tmp/sinkd-admin.cookie -X POST http://127.0.0.1:17450/api/logout >/dev/null
if curl -sf -o /dev/null -b /tmp/sinkd-admin.cookie http://127.0.0.1:17450/api/dashboard; then
    echo "admin dashboard stayed open after logout" >&2
    exit 1
fi
rm -f /tmp/sinkd-admin.cookie /tmp/sinkd-preview.hdr /tmp/sinkd-preview.png /tmp/sinkd-del.json
