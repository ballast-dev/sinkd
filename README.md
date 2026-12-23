# sinkd

Keep folders in step across your own computers.

Needs libreflect (`reflect.pc`).

```
just build
just scenario
```

`just build` builds the workspace for the host target. `just docker build` builds static musl `sinkd` / `sinkd-srv` in Docker. `just scenario` runs the host tests, then the Alpine compose suite.
