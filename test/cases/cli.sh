echo "cli ls add rm"
compose exec -T alice sinkd --state-dir /var/lib/sinkd ls > /tmp/sinkd-alice-ls.txt
grep -q sync /tmp/sinkd-alice-ls.txt
rm -f /tmp/sinkd-alice-ls.txt
compose exec -T alice sh -c 'mkdir -p /home/tony/docs && echo cli > /home/tony/docs/from-cli.txt'
compose exec -T alice sinkd --state-dir /var/lib/sinkd --runtime-dir /run/sinkd add /home/tony/docs
wait_has server from-cli.txt /data cli
compose exec -T alice sinkd --state-dir /var/lib/sinkd --runtime-dir /run/sinkd rm /home/tony/docs
compose exec -T alice test -f /home/tony/docs/from-cli.txt
