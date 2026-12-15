# sinkd protocol

Control is Zenoh over mutual TLS. File bytes are a plain TCP connection with libreflect on both ends. There is no rsync and no SSH on the normal path. `sinkd ssh` remains a one-shot fallback.

Default ports, all bound by the server: Zenoh `7447`, data `7448`, pair `7449`. The admin site is `7450`.

## Pairing

The server prints a 6-digit code (`--pair-code` pins it for tests). The admin site can also arm a code for 10 minutes; that code is used for the next pair attempt, ahead of a random one. The client connects to the pair port and exchanges length-prefixed frames (u32 big-endian length, then bytes):

1. client id
2. server `ready` (the code is not sent on the socket)
3. the code the operator typed
4. server `ok` or `no`
5. server id, CA pem, client cert pem, client key pem, 32-byte secret

Later requests carry that secret. The server compares it in constant time.

`sinkd pair` accepts `sinkd://<host>:<pair-port>?code=<code>` in place of the host. The code is still sent only on the pair socket, after `ready`.

The client control socket (`sinkd.sock`) answers `status` with one JSON line: `hub` (`online` or `offline`, from the hub liveliness token), `paused`, `anchors` (key, path, last_sync, error), and `transfer` (anchor, bytes, total) while a copy is running. `pause` and `resume` stop and start syncing. `stop` and `reload` are unchanged.

## Sync

The client queries `sinkd/v1/<server_id>/rpc` with a postcard `Request`. A grant is a single-use 16-byte token, a 30s lease, and the data port. The client writes the token, then both sides run libreflect on the socket (client sends on push, server sends on pull). The server bumps that anchor's generation only after a successful push and publishes `sinkd/v1/<server_id>/events/<anchor_key>`.

A push whose basis is not the anchor head is rejected. The client keeps dirty files under its state directory (`conflicts/<anchor_key>/`) and pulls. It does not push again on its own.

A client with no basis file pulls with delete off and update-only on, then pushes.

`anchor_id` is the FNV-1a hex of the canonical path. Personal trees live at `{sync_root}/{user}/{anchor_id}/`. Shared trees live at `{sync_root}/share/{anchor_id}/`.

Stop and reload go over a Unix socket, `$XDG_RUNTIME_DIR/sinkd.sock` or `sinkd-srv.sock`, not over Zenoh.

The request `version` must be `1`. Anything else is refused. Nothing older is accepted.

## Get

`Body::Get { anchor_key, path }` copies one file or one directory out of an existing anchor. `path` is relative to the anchor root and may not contain `..`. The reply is `Granted` with `client_sends: false`. `dir` is true when `path` is a directory. The hub sends that path with libreflect and does not bump the anchor generation.
