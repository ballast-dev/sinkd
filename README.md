# sinkd

Keep folders in step across your own computers.

Needs libreflect (`reflect.pc`).

```
cargo build --release
just test-local
just test
```

The desktop window is crate `sinkd-ui`. Build it for the host target; Linux headless bins stay musl.

```
cargo build -p sinkd-ui --target aarch64-apple-darwin
```
