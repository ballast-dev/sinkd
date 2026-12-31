echo "push"
compose exec -T alice sh -c 'echo hello > /home/tony/sync/a.txt'
wait_has server a.txt /data hello

echo "fan-out"
wait_has bob a.txt /home/tony/sync hello

echo "edit and delete"
compose exec -T bob sh -c 'echo edited > /home/tony/sync/a.txt'
wait_has server a.txt /data edited
wait_has alice a.txt /home/tony/sync edited
compose exec -T bob sh -c 'rm /home/tony/sync/a.txt'
wait_gone server a.txt /data
wait_gone alice a.txt /home/tony/sync

echo "stale push"
compose exec -T alice sh -c 'echo base > /home/tony/sync/c.txt'
wait_has bob c.txt /home/tony/sync base
compose pause bob
compose exec -T alice sh -c 'echo alice-wins > /home/tony/sync/c.txt'
wait_has server c.txt /data alice-wins
printf 'bob-local\n' > /tmp/sinkd-bob-c.txt
touch -d '+1 hour' /tmp/sinkd-bob-c.txt
docker cp /tmp/sinkd-bob-c.txt "$(compose ps -q bob):/home/tony/sync/c.txt"
rm -f /tmp/sinkd-bob-c.txt
compose unpause bob
wait_has bob c.txt /home/tony/sync bob-local 100
wait_has server c.txt /data bob-local 100
found=0
for _ in $(seq 1 100); do
    if compose exec -T bob sh -c 'find /root/sinkd/_conflicts_ /home/tony/sinkd/_conflicts_ -type f -name "*sinkd-conflict*" 2>/dev/null | grep sinkd-conflict >/dev/null'; then
        found=1
        break
    fi
    sleep 0.5
done
[[ "$found" -eq 1 ]]

echo "late joiner"
compose exec -T alice sh -c 'echo from-hub > /home/tony/sync/from-hub.txt'
wait_has server from-hub.txt /data from-hub
compose --profile carol up -d carol
wait_log carol "watching"
compose exec -T carol sh -c 'echo carol > /home/tony/sync/carol-only.txt'
wait_has carol from-hub.txt /home/tony/sync from-hub
wait_has carol carol-only.txt /home/tony/sync carol
wait_has server carol-only.txt /data carol

echo "restart"
compose exec -T alice sh -c 'echo after > /home/tony/sync/restart.txt'
wait_has server restart.txt /data after
compose restart server
for _ in $(seq 1 40); do
    curl -sf -o /dev/null http://127.0.0.1:17450/api/session && break
    sleep 0.5
done
curl -sf -o /dev/null http://127.0.0.1:17450/api/session
compose exec -T server test -s /data/.sinkd/anchors.toml
curl -sf -c /tmp/sinkd-admin.cookie -H 'content-type: application/json' \
    -d '{"password":"password1"}' http://127.0.0.1:17450/api/login >/dev/null
curl -sf -b /tmp/sinkd-admin.cookie http://127.0.0.1:17450/api/dashboard >/dev/null
rm -f /tmp/sinkd-admin.cookie
compose exec -T alice sh -c 'echo after2 > /home/tony/sync/restart.txt'
wait_has server restart.txt /data after2

echo "ignore push"
compose exec -T alice sh -c 'printf "build/\n!build/keep/\n" > /home/tony/sync/.gitignore'
wait_has server .gitignore /data 'build/'
wait_has bob .gitignore /home/tony/sync 'build/'
compose exec -T alice sh -c 'cd /home/tony/sync && mkdir -p build/keep && echo x > build/x.txt && echo y > build/keep/y.txt'
wait_has server y.txt /data y
wait_has bob y.txt /home/tony/sync y
assert_absent server x.txt /data
assert_absent bob x.txt /home/tony/sync

echo "pull delete keeps ignored"
compose exec -T bob sh -c 'mkdir -p /home/tony/sync/build && echo bob > /home/tony/sync/build/bob.txt'
compose exec -T alice sh -c 'echo t > /home/tony/sync/tracked.txt'
wait_has bob tracked.txt /home/tony/sync t
compose exec -T alice sh -c 'rm /home/tony/sync/tracked.txt'
wait_gone bob tracked.txt /home/tony/sync
wait_gone server tracked.txt /data
compose exec -T bob grep -q bob /home/tony/sync/build/bob.txt
assert_absent server bob.txt /data

echo "hub concurrency"
compose exec -T alice sh -c 'printf "sync_skip/\n" >> /home/tony/sync/.gitignore'
wait_has server .gitignore /data 'sync_skip/'
wait_has bob .gitignore /home/tony/sync 'sync_skip/'
burst='mkdir -p /home/tony/sync/sync_skip
for i in 1 2 3 4 5; do
  echo h > /home/tony/sync/sync_skip/sync-hidden-$i.txt
  echo s > /home/tony/sync/sync-sent-$i.txt
done'
compose exec -T alice sh -c "$burst"
for i in 1 2 3 4 5; do
    wait_has server "sync-sent-$i.txt" /data s
    assert_absent server "sync-hidden-$i.txt" /data
done
