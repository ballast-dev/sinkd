# Unifying sinkd and sinkd-ui (Enhanced Level 2)

This document is the architecture plan for combining the **sinkd** client stack and **sinkd-ui** desktop app without compromising the **shell-first** ecosystem. The hub **server SPA** ([`sinkd-server/web/`](../sinkd-server/web)) stays separate.

## Goals

| Goal | Meaning |
|------|---------|
| Shell-first | Headless `sinkd` / `sinkd-srv`, stable CLI output, Unix control socket, man pages, and scripts remain the contract of record. |
| Optional rich UI | **sinkd-ui** (Iced) gets typed APIs, live progress, and fast hub browsing by linking the same libraries the CLI uses—not by forking behavior. |
| One implementation | Protocol, hub RPC, downloads, pairing, and config live in shared crates; CLI formats text, UI binds to types and streams. |
| Companion sync | Continuous sync stays in a **daemon** (systemd, launchd, or manual `sinkd`) by default; the window does not have to own `run()`. |

## Non-goals

- Merging the hub admin web UI into the desktop app.
- Replacing libreflect on the data plane (TCP + token + reflect stays).
- Requiring the UI for any sync or hub operation.
- Embedding `sinkd_client::run()` in the GUI as the only supported mode.

---

## Current state

```mermaid
flowchart LR
  subgraph sinkd_ui [sinkd-ui process]
    Iced[Iced window / tray]
    DaemonGlue[daemon.rs]
  end
  subgraph child [Child processes]
    Sinkd[sinkd daemon]
    SinkdSrv[sinkd-srv local hub]
    Oneshot[sinkd ls / get / pair]
  end
  subgraph hub [Remote or local hub]
    Zenoh[Zenoh RPC 7447]
    Data[TCP + libreflect 7448]
    Pair[Pair TCP 7449]
  end
  Iced --> DaemonGlue
  DaemonGlue -->|"Unix socket"| Sinkd
  DaemonGlue -->|spawn| Sinkd
  DaemonGlue -->|spawn| SinkdSrv
  DaemonGlue -->|stdout TSV| Oneshot
  Sinkd --> Zenoh
  Oneshot --> Zenoh
  Oneshot --> Data
  Sinkd --> Data
```

**sinkd-ui** intentionally avoids linking Zenoh. It shells out to installed `sinkd` / `sinkd-srv` and parses tab-separated `ls` output and `get` progress lines. That keeps the UI decoupled but duplicates work the **`sinkd_client`** library already does.

**sinkd** is already layered:

| Crate | Role |
|-------|------|
| [`sinkd-proto`](../sinkd-proto) | Postcard `Request` / `Reply` on Zenoh; no file bytes |
| [`sinkd-core`](../sinkd-core) | Config, mTLS Zenoh session, control socket |
| [`sinkd-client`](../sinkd-client) (package `sinkd`, lib `sinkd_client`) | `run()`, `list()`, `get()`, `pair()`, watch loop |
| [`sinkd-server`](../sinkd-server) | Hub: Zenoh queryable, data TCP, pair TCP, embedded admin SPA |
| [`sinkd-reflect`](../sinkd-reflect) | Safe libreflect jobs; progress callbacks |

---

## Target architecture

```mermaid
flowchart TB
  subgraph shell [Shell ecosystem]
    BinSinkd[sinkd / sinkd-srv binaries]
    TSV[Stable stdout: ls tabs, get progress/done]
    Socket[Unix socket: stop reload pause status]
    Scripts[man pages scripts CI scenario tests]
  end
  subgraph core [Shared implementation]
    Lib[sinkd_client + sinkd_core + sinkd_proto]
    HubMod[hub:: typed hub operations]
    Format[CLI format layer]
    Reflect[sinkd_reflect]
  end
  subgraph ui [sinkd-ui workspace member]
    Iced[Iced / tray]
    Bridge[Tokio bridge task]
  end
  BinSinkd --> Format
  Format --> HubMod
  HubMod --> Lib
  Lib --> Reflect
  Iced --> Bridge
  Bridge --> HubMod
  Lib --> TSV
  Lib --> Socket
```

### Invariant

Every capability the UI gains must either:

1. Already exist as a subcommand or control-socket command, or  
2. Gain a **scriptable** counterpart when we add a UI-only shortcut (e.g. `sinkd status --follow` when UI subscribes to richer status).

The **library is shared**; the **shell stays the public contract**.

---

## Three roles inside `sinkd_client`

One crate, clear boundaries (optional future split: tiny `sinkd-hub` if we need to keep GUI deps out of the daemon binary).

| Role | Consumers | Responsibility |
|------|-----------|------------------|
| **Daemon** | `sinkd` default run, systemd units | `run()`, watches, sync loop, `status::Live`, control socket |
| **Hub** | CLI one-shots, UI browser / downloads | Paired client talks to hub: anchors, list dir, get file—**daemon need not be running** |
| **Format** | CLI only | `format_anchors`, `format_listing`, stdout progress throttling |

The UI calls **Hub** + **daemon control** via `sinkd_core::notify` (or the socket). It does **not** use `Command::new("sinkd")` for `ls` / `get` / `pair`.

---

## Hub API (typed)

Add functions that return [`sinkd_proto`](../sinkd-proto) types (or thin newtypes), for example:

- `hub::anchors(settings) -> Vec<AnchorInfo>`
- `hub::list(settings, anchor_key, dir) -> Listing { head, entries: Vec<EntryInfo> }`
- `hub::get(settings, key, path, out, progress) -> sinkd_reflect::Stats` (wrap existing `get` logic)

Existing `list()` becomes a thin wrapper:

```text
hub::list(...).map(|l| format_listing(l.head, &l.entries))
```

**CLI:** unchanged tab-separated stdout.  
**UI:** [`listing.rs`](https://github.com/ballast-dev/sinkd-ui/blob/main/src/listing.rs) keeps sort, crumbs, and display only—not wire parsing.

Settings use `load_client` / shared TOML types from [`sinkd-core`](../sinkd-core). UI-only preferences stay in `ui.toml` as today.

---

## `HubClient` (session reuse)

Each `sinkd ls` opens Zenoh, issues one RPC, closes. That is correct for scripts; a file browser benefits from reuse.

**`HubClient`** holds an open `zenoh::Session` and paired `ClientBundle`:

- `anchors()`, `list(key, dir)`, `get(...)` without reconnecting each time  
- Explicit `close()`—no hidden global session  

**Shell:** one-shot `sinkd ls` remains default. A persistent CLI session (`sinkd ls --session` or similar) is optional later; scripts do not require it.

---

## Progress and libreflect

Data transfers use TCP + token + [`sync_socket`](../sinkd-reflect/src/lib.rs). Progress today is `Fn(u64, u64)` on a library thread.

### Shared stack

| Layer | Shell today | Enhanced |
|-------|-------------|----------|
| **reflect** | bytes / total | Richer `Progress` (phase, optional current path)—you own libreflect C API |
| **client** | callback into `get` / `run` | `ProgressReporter` or channel sender shared by CLI and UI |
| **CLI** | `progress\tB\tT`, `done\tfiles\tbytes` | Same lines from shared reporter; optional `sinkd get --json-progress` later |
| **UI** | subprocess parse | iced stream from channel |

**reflect** enhancements (ergonomic, UI-agnostic):

- Current path and phase (hashing, send, receive, delete sweep) in callbacks.  
- Cooperative **cancel** (`reflect_job_cancel` or flag) so UI cancel does not assume killing a child `sinkd get`. Shell continues to treat SIGINT as cancel unless we document otherwise.

---

## Daemon and tray (companion model)

| Concern | Approach |
|---------|----------|
| Continuous sync | **Out-of-process** `sinkd` (systemd user/system, launchd, or Direct spawn) |
| Hub browse / download | **In-process** hub API; only needs paired state + certs |
| Pause / stop / reload | Unix socket (`stop`, `reload`, `pause`, `resume`) or `sinkd_core::notify` |
| Tray / window state | Socket `status` JSON today; optional richer subscription when supervising |

**Default:** production installs use **systemd (or equivalent)**; UI is a controller and browser, not the only way to run sync.

### Operating modes (optional “Level 3” variant)

| Mode | Who runs `run()` | Use case |
|------|------------------|----------|
| **A — Production (default)** | `sinkd.service` / manual `sinkd` | Shell-first, headless sync |
| **B — Direct** | Child process `sinkd` (today) | No unit installed; window starts daemon |
| **C — Supervise (opt-in)** | In-process `run()` on background Tokio task | Single-artifact install; not required for core UX |

Enhanced Level 2 does **not** require mode C. Most UX wins come from Hub + progress, not from embedding the watch loop.

---

## Shell parity enhancements

Small CLI additions that keep scripts and UI on the same schema:

| Command | Purpose |
|---------|---------|
| `sinkd status --once` | Print one JSON line (same as socket `status`), exit 0 |
| `sinkd status --follow` | Line-delimited JSON on each change; `jq` without socket |
| `sinkd get --json-progress` | Optional; only if structured progress lands in reflect |

UI uses in-process `status::Live` only when **supervising**; otherwise socket or `--follow`.

---

## Control plane recap

| Port / path | Protocol | Purpose |
|-------------|----------|---------|
| 7447 | Zenoh TLS mTLS | RPC, events, liveliness |
| 7448 | TCP + token + reflect | Bulk sync / get |
| 7449 | TCP framed | Pairing |
| 7450 | HTTPS | Server admin SPA (unchanged) |
| `$XDG_RUNTIME_DIR/sinkd.sock` | line commands | `stop`, `reload`, `status`, `pause`, `resume` |

Hub **list** / **get** use Zenoh RPC + data port only; they do not require the watch daemon to be up.

---

## Repository layout

1. Add **sinkd-ui** as a workspace member in [`Cargo.toml`](../Cargo.toml).  
2. **sinkd-ui** path-depends on `sinkd-client`, `sinkd-core`, `sinkd-proto`—not Zenoh directly.  
3. Align **license**: linked UI uses **GPL-3.0-or-later** with the rest of sinkd ([`LICENSE`](../LICENSE)).  
4. **CI**: build `sinkd`, `sinkd-srv`, `sinkd-ui`; keep [`scenario`](../scenario) tests **process-based** for the shell contract; add unit tests for `hub::` typed APIs.  
5. Packaging: continue shipping headless `sinkd` and desktop `sinkd-ui` artifacts; optionally a combined installer later.

---

## Duplication removed

| Today (sinkd-ui) | After unify |
|------------------|-------------|
| `daemon::run(["ls", ...])` + TSV parse | `hub::list` / `HubClient` |
| `daemon::get` subprocess + stdout parse | `hub::get` + progress channel |
| `config.rs` TOML duplicate | `load_client` + `ui.toml` only |
| Log scrape + stdin for local `pair` | `sinkd_client::pair` (+ helper for local hub code) |
| Spawn for every hub operation | Session reuse via `HubClient` |

**Unchanged for shell users:** `sinkd ls`, `sinkd get`, `sinkd pair`, socket verbs, scenario integration tests.

---

## Implementation order

1. **Extract `hub::anchors` / `hub::list`**; keep `list()` as `format_*` wrapper; tests on proto round-trip.  
2. **Wire sinkd-ui** `daemon::run` / `get` to library behind a **Tokio bridge** (Iced `smol` + isolated `Runtime` or blocking pool—same boundary as today’s download thread).  
3. **`HubClient`** session type; UI browser uses it; CLI stays one-shot.  
4. **reflect** richer `Progress` + cancel; plumb through `get` and daemon transfers; optional CLI JSON flag.  
5. **`sinkd status --once` / `--follow`** for script parity.  
6. **Monorepo**: move sinkd-ui into workspace; delete subprocess glue where library replaces it; keep spawn paths for **daemon lifecycle** (modes A/B).

---

## Success criteria

- [ ] `just test` / scenario still run client and server as **separate processes**.  
- [ ] No regression in tab-separated `sinkd ls` / `sinkd get` output.  
- [ ] sinkd-ui lists hub directories **without** invoking `sinkd` on `PATH` for browse/download.  
- [ ] Paired state and `client.toml` are the single source of truth for UI and CLI.  
- [ ] Server SPA unchanged; no new requirement to run the desktop app for sync.

---

## References

- Client library entry points: [`sinkd-client/src/lib.rs`](../sinkd-client/src/lib.rs) (`run`, `list`, `get`, `pair`).  
- CLI formatting: [`sinkd-client/src/main.rs`](../sinkd-client/src/main.rs).  
- Control socket: [`sinkd-core/src/control.rs`](../sinkd-core/src/control.rs).  
- UI glue today: [sinkd-ui `src/daemon.rs`](https://github.com/ballast-dev/sinkd-ui/blob/main/src/daemon.rs).  
- Messages: [`sinkd-proto/src/lib.rs`](../sinkd-proto/src/lib.rs).