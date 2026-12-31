echo "tilde notes match across homes"
compose --profile laptop up -d laptop
wait_log laptop "watching"
compose exec -T laptop sh -c 'mkdir -p /Users/tony/notes && echo from-laptop > /Users/tony/notes/same.txt'
compose exec -T alice sh -c 'mkdir -p /home/tony/notes'
compose exec -T -e HOME=/Users/tony laptop sinkd --state-dir /var/lib/sinkd --runtime-dir /run/sinkd add '~/notes'
compose exec -T alice sinkd --state-dir /var/lib/sinkd --runtime-dir /run/sinkd add '~/notes'
wait_has alice same.txt /home/tony/notes from-laptop
wait_has laptop same.txt /Users/tony/notes from-laptop
