![img](docs/brand/wordmark-black.png)

## Deployable Cloud

### Why?
1. I got tired of paying cloud provider bills
1. Every cloud provider forces you into their ecosystem, `sinkd` comes to you
1. I work on many different machines (linux primarily) and I needed a dead simple solution (CLI first design)
1. Self-Hosting I believe is the future, `sinkd` is a foundational app to excel in this space
1. I spend so much time _transferring_ work from one machine to another, yes there is `git` but that's slow and I want to go fast. 

### How?
Well first I used the venerable `rsync` as my engine with MQTT ergonomics to have the coordination across machines. 
Now I use [zenoh](https://zenoh.io) (excellent work by eclipse) and wrote my own engine `reflect`! **Much faster than rsync** 🦾

### Features
1. **No Dependencies!** That's right, `sinkd` is fully contained. 
1. **Simple**: Setup should be a breeze, that was a requirement from the start. Packaging is first class.
1. **Fast**: I don't want any machine to feel the weight of this program, speed is _the_ paramount goal. 
1. **CLI first, GUI second**: So many cloud tools require you clicking around, while this is nice I live in a different world. `sinkd` will always remain a command line friendly tool for those who work on computers without screens.
1. **Anchors**: List of configurable folders to sync. Honors `.gitignore` by default. Add ignore rules (gitignore syntax) to any folder; conflicts land in `~/sinkd/_conflicts_/`. 
1. **Your cloud, not theirs**: `sinkd-srv` provides a friendly website. Browse from the hub or the desktop app without duct-taping Nextcloud on top of mesh sync.
1. **Optional encryption on the hub** — Push ciphertext if you don't trust the disk on the machine running the server. Different model than peer-to-peer plaintext between your own devices.
1. 🪞`<->`🪞 - `reflect` beats `rsync` on every benchmark. This is how `sinkd` is fast.


## Install
Check out [releases](https://github.com/ballast-dev/sinkd/releases) and install the relevant package for you. If you are on a custom linux distro, no worries, the tarballs contain musl built binaries which mean they will run on any system with a linux kernel.

## Build
<details>
<summary>Prerequisites</summary>

- `just`
    ```bash
    curl -fsSL https://just.systems/install.sh | sudo bash -s -- --to /usr/local/bin
    ```

- `rust`
    ```bash
    # use package manager or `rustup`
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
    ```

- `docker`
    ```bash
    curl -fsSL https://get.docker.com | sudo sh
    ```

</details>

Type `just` to see the list of recipes
```bash
❯ just 
Available recipes:
    lint TARGET=host     # run clippy
    build TARGET=host    # build sinkd and sinkd-srv
    build-ui TARGET=host # build sinkd-ui
    clean
    run-client
    run-server
    version
    bump PART
    pkg ...
    test ...
```
then `just build` 😎
