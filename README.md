# sinkd

Keep folders in step across your own computers.

Needs libreflect (`reflect.pc`).

```
just build
just scenario
```

`just build` builds the workspace for the host target. `just test` runs workspace tests (musl on CI). `just test-ui` runs `sinkd-ui` tests. `just scenario` runs the Alpine compose suite under `test/docker/`. Linux and desktop packages from `just pkg build` land in `dist/`.
