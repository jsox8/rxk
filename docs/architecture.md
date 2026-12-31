# Architecture

## Shape

```
editor / compiler ──▶ checkout files ──▶ watcher ─┐
rxk CLI ──────────▶ loopback WebSocket ─────────┼─▶ Target task ──▶ plugin ──▶ Studio
Studio panel ───────▶ same WebSocket ─────────────┘        │
                                                      state file
```

| Module | Responsibility |
|---|---|
| `manifest`, `plan` | Pure data: what a tree is, what differs, what conflicts, how an interrupted write is classified |
| `scan`, `watch` | Files to manifest; coalesced change notices |
| `git` | Read-only worktree discovery and identity |
| `config`, `home` | `rxk.json`; trust, pairings and state outside the repository |
| `compile` | Runs one approved build with a timeout |
| `target` | The only owner of state; every operation runs here in order |
| `server`, `protocol` | Handshake, limits, message types |
| `daemon`, `cli`, `plugin` | Wiring, commands, plugin packaging |

In the plugin, `Session` holds the connection and fencing, `Tree` reads and writes instances, `View` is the panel and `Host` is the only module that wraps Studio services.

## A switch

1. **Prepare.** Open the destination, build it if configured, scan it, and freeze its manifest.
2. **Check.** Raise the generation. Ask Studio for a snapshot and diff it against ownership and the frozen manifest. Any conflict, or a preview that no longer matches, ends here with nothing written.
3. **Record.** Save the pending transition with before and after digests.
4. **Apply.** The plugin preflights every path, then writes under one undo recording. If a step fails it cancels the recording and restores whatever is still rxk's own write.
5. **Verify.** Studio's readback must match the frozen manifest.
6. **Commit.** Save the new active checkout, ownership and revision together.

If the process or connection dies between 3 and 6, the next connection compares Studio with the record. All after: the switch is finished. All before: it is dropped. Anything else: rxk blocks and waits for Retry.

## Review of the brief

The core of the brief holds up: one writer, fencing, write-ahead state, readback, and blocking on doubt. These are the places where M0 departs from it or makes it more specific.

### Departures

| Brief | M0 | Why, and the cost |
|---|---|---|
| "First prove one **existing** ModuleScript updates" | A script that was already there is left alone until the developer takes it over from a preview. Only exact matches qualify. | Nothing proves who owns an existing script, and a wrong guess deletes someone's work. Ownership is recorded after the switch is verified, because undoing an interrupted first switch removes everything rxk owns. **Cost:** one extra click for a place already filled by Rojo. |
| Attach session, epoch, generation, operation ID and **revision** to every message | Session, place, epoch, generation and operation, compared as one value. No revision. | Generation rises on every attempt and operation is unique, so revision cannot reject anything the others accept. |
| Bounded channels | Watcher events merge into a set of changed paths instead | A full channel would lose events. A set only grows with distinct paths, and an operating system overflow forces a full rescan. |
| "Approved build command" | A separate `rxk trust` command, not in the proposed CLI | It pins a digest of `rxk.json`, so a pulled branch cannot change a command that was already approved. **Cost:** one extra step, repeated when `rxk.json` changes. |

### Made more specific

| Brief | M0 |
|---|---|
| "Validate both peers" | Both sides prove they know the secret without sending it. Any local program can take the port while rxk is stopped, and it must learn nothing and be unable to send writes. |
| Unobserved compilation | Without `build`, rxk reports the build as unknown. With it, rxk is the only thing that runs the compiler, and ignores output events. |
| A temporarily missing root | A root that exists but holds no scripts is also treated as missing. Any removal waits for 300 ms of quiet and is then planned again. |

### Not done

- The comparison of roblox-ts watch mode with and without `--writeOnlyChanged`, and any comparison with Rojo. Both need a real project and Studio.

### Bottlenecks

| Risk | Handling |
|---|---|
| Re-reading 3,000 files per save | Files are cached by size, time and inode. A save reads only the changed file. Files changed within the timestamp granularity are read again. |
| Snapshot of the whole tree per save | A save uses the last verified manifest and per-path before digests. Full snapshots happen on connect, preview and switch. |
| Quadratic lookups in flat folders | Instances are located once in preflight. Applying 3,000 scripts in one folder fell from 9.6 s to 0.13 s under Lune. |
| Git status on many worktrees blocking edits | Runs outside the target task. |
| Large first sync | Sent in 512 KiB chunks with an acknowledgement for each. |
| Filesystem event latency | Outside rxk's control and included in the figures below. |

### Dependencies

65 crates in total from 8 direct ones.

| Crate | Reason |
|---|---|
| tokio, tokio-tungstenite, futures-util | Sockets, timers and child processes on one thread; a maintained WebSocket |
| notify | Native file events. Version 8, because 9 needs a newer compiler than the pinned 1.90. |
| serde, serde_json | Messages, config and state |
| blake3 | Same hash as Studio's `EncodingService`; portable build with no C or assembly |
| getrandom | Tokens and pairing codes |

Written by hand instead of adding a crate: argument parsing, Git porcelain parsing, plugin packaging, error types.

## Measurements

Apple M3 Pro, release build, 3,000 scripts, one run with nothing else running. **Except where a row says otherwise, the peer is a fake written in Rust, so no Studio time is included.** These are not comparable with Rojo figures. Studio figures come from [studio-checklist.md](studio-checklist.md).

`cargo test --release --test it -- --ignored measure --nocapture`

| Measure | Result |
|---|---|
| Save to write received, 100 edits | median 61 ms, p95 65 ms, max 76 ms |
| Burst of 50 files, all received | 58 ms |
| Daemon start to caught up after an offline edit, 10 restarts, without the plugin's retry wait of up to 3 s | median 214 ms, max 422 ms |
| First sync of 3,000 scripts | 219 ms |
| Six changed scripts between two 3,000-script checkouts | 6 writes |
| Save to verified in the Studio panel, 100 edits, four-script tree | median 39 ms, p95 55 ms, max 96 ms |
| Save to verified in the Studio panel, 100 edits, 3,000 scripts | median 68 ms, p95 84 ms, max 96 ms |
| Restart to verified in Studio after `kill -9`, 3,000 scripts, 16 restarts | 0.5 to 1.2 s |
| Applying 3,000 scripts inside Studio 0.751, plugin code only | 212 ms in nested folders, 164 ms in one folder |
| Snapshot of 3,000 scripts inside Studio | 31 to 43 ms |
| Six updates among 3,000 scripts inside Studio | 1.5 to 6 ms |
| Idle, no Studio connected, 20 s | under 10 ms CPU, 6 to 8 MB resident |
| Binary | 2.4 MB |

## Known limits in M0

- ModuleScripts and Folders only. `init`, `.server`, `.client`, JSON, models and symlinks block with the file's path.
- One target, one Studio window, one daemon on port 47880. The plugin always uses that port.
- roblox-ts still needs its Rojo project file to resolve imports. Packages in `node_modules` use `init` files, so projects that import them must wait for M2.
- Studio's Undo does not revert script text written through `UpdateSourceAsync` (seen in Studio 0.751). A save therefore adds no undo step. Undoing a switch brings back removed scripts and drops created ones but keeps the new text, so rxk remembers what it removed and blocks until the switch is redone.
- Replacing a Folder with a ModuleScript of the same name, or the reverse, blocks.
- A build that times out has its own process stopped, not processes it started. Call the compiler directly instead of through `npx` or `npm run`.
- Tested on macOS only. On Linux, notify may stop watching an output directory that was deleted and recreated quickly.
- Recovery from a watcher overflow is tested only at the unit level.

## What automated tests cannot show

The end-to-end test runs the real `Session`, `Tree` and `View` code with Lune's Roblox instances. A separate test draws the panel and clicks through it. Neither covers Studio's networking, script editor, undo history, playtests or rendering. Those were checked by hand, and what remains is listed in [studio-checklist.md](studio-checklist.md).
