echo "wiped hub does not delete local files"
compose exec -T alice sh -c 'echo keep-me > /home/tony/sync/wipe-keep.txt'
wait_has server wipe-keep.txt /data keep-me
compose stop alice bob
compose stop server
compose run --rm --no-deps --entrypoint sh server -c 'rm -rf /data/tony /data/.sinkd'
compose start server
for _ in $(seq 1 40); do
    curl -sf -o /dev/null http://127.0.0.1:17450/api/session && break
    sleep 0.5
done
curl -sf -o /dev/null http://127.0.0.1:17450/api/session
compose start alice bob
wait_log alice "watching"
sleep 3
compose exec -T alice grep keep-me /home/tony/sync/wipe-keep.txt >/dev/null
