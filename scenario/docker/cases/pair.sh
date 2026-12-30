echo "pair: wrong code is rejected"
fp=$(fingerprint)
if compose run --rm --no-deps -e SINKD_PASSWORD=password1 --entrypoint sinkd alice \
    --state-dir /tmp/bad pair server --code 000000 --pair-port 7449 --user tony --fingerprint "$fp"; then
    echo "wrong pair code was accepted" >&2
    exit 1
fi

echo "pair: wrong password is rejected"
if compose run --rm --no-deps -e SINKD_PASSWORD=wrong-password --entrypoint sinkd alice \
    --state-dir /tmp/bad-pass pair server --code 424242 --pair-port 7449 --user tony --fingerprint "$fp"; then
    echo "wrong password was accepted" >&2
    exit 1
fi

echo "pair: wrong fingerprint is rejected"
if compose run --rm --no-deps -e SINKD_PASSWORD=password1 --entrypoint sinkd alice \
    --state-dir /tmp/bad-fp pair server --code 424242 --pair-port 7449 --user tony --fingerprint 00; then
    echo "wrong fingerprint was accepted" >&2
    exit 1
fi
