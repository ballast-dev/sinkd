if compose exec -T alice sh -c 'command -v reflect >/dev/null'; then
    echo "ssh delete"
    compose exec -T server /usr/sbin/sshd
    compose exec -T alice sh -c 'mkdir -p /root/.ssh && test -f /root/.ssh/id_ed25519 || ssh-keygen -q -t ed25519 -N "" -f /root/.ssh/id_ed25519
        printf "Host server\n  StrictHostKeyChecking no\n  UserKnownHostsFile /dev/null\n  LogLevel ERROR\n" > /root/.ssh/config'
    pub=$(compose exec -T alice cat /root/.ssh/id_ed25519.pub)
    compose exec -T -e PUB="$pub" server sh -c '
        # adduser -D leaves tony locked; sshd then rejects the offered key.
        passwd -u tony
        install -d -o tony -g tony -m 700 /home/tony/.ssh
        echo "$PUB" > /home/tony/.ssh/authorized_keys
        chown tony:tony /home/tony/.ssh/authorized_keys && chmod 600 /home/tony/.ssh/authorized_keys
        install -d -o tony -g tony /home/tony/dst/build
        echo extra > /home/tony/dst/extra.txt && echo remote > /home/tony/dst/build/remote.bin
        chown -R tony:tony /home/tony/dst'
    compose exec -T alice sh -c 'mkdir -p /tmp/ssh-src/build && cd /tmp/ssh-src \
        && printf "build/\n" > .gitignore && echo keep > keep.txt && echo local > build/local.bin \
        && sinkd ssh tony@server:/home/tony/dst/ --anchor /tmp/ssh-src --delete'
    wait_has server keep.txt /home/tony/dst keep
    wait_gone server extra.txt /home/tony/dst
    assert_absent server local.bin /home/tony/dst
    if ! compose exec -T server test -f /home/tony/dst/build/remote.bin; then
        echo "sinkd ssh --delete removed a remote path the local .gitignore ignores" >&2
        exit 1
    fi
else
    echo "ssh delete: skipped, no reflect binary in the image (use just docker build)"
fi
