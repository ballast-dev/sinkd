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
