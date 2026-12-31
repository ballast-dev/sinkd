echo "clear transfer shows file bytes on 7448"
marker="plain-marker-$$"
compose exec -T server sh -c 'tcpdump -i eth0 -A -c 40 port 7448 > /tmp/plain.cap 2>/tmp/plain.err &'
sleep 1
compose exec -T -e MARKER="$marker" alice sh -c 'echo "$MARKER" > /home/tony/sync/plain-cap.txt'
wait_has server plain-cap.txt /data "$marker"
sleep 1
if ! compose exec -T -e MARKER="$marker" server sh -c 'grep -F "$MARKER" /tmp/plain.cap'; then
    echo "unencrypted transfer hid the file bytes" >&2
    compose exec -T server cat /tmp/plain.err || true
    exit 1
fi

echo "encrypted transfer hides file bytes on 7448"
secret="sealed-marker-$$"
compose stop alice bob
compose rm -f alice bob
SINKD_ENCRYPT=1 compose up -d alice bob
wait_log alice "watching"
wait_log bob "watching"
compose exec -T server sh -c 'tcpdump -i eth0 -A -c 80 port 7448 > /tmp/sealed.cap 2>/tmp/sealed.err &'
sleep 1
compose exec -T -e SECRET="$secret" alice sh -c 'echo "$SECRET" > /home/tony/sync/sealed-cap.txt'
wait_has server sealed-cap.txt /data "$secret"
sleep 1
if compose exec -T -e SECRET="$secret" server sh -c 'grep -a -F "$SECRET" /tmp/sealed.cap'; then
    echo "encrypted transfer leaked file bytes" >&2
    exit 1
fi
