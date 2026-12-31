# Architecture

## Shape

```
editor / compiler ──▶ checkout files ──▶ watcher ─┐
rxk CLI ──────────▶ loopback WebSocket ─────────┼─▶ Target task ──▶ plugin ──▶ Studio
AI agent ─▶ rxk mcp ▶ same WebSocket ─────────────┤        │
Studio panel ───────▶ same WebSocket ─────────────┘        │
                                                      state file
```

| Module | Responsibility |
|---|---|
| `manifest`, `plan` | Pure data: what a tree is, what differs, what conflicts, how an interrupted write is classified |
| `project` | Reads the parts of a Rojo project that place code; pure |
| `scan`, `files` | Files to manifest; one content cache shared by all targets |
| `deps` | Notes packages that are missing, unreachable or older than the lock file |
| `watch` | Coalesced change notices; one set of watchers per checkout |
| `git` | Read-only worktree discovery and identity |
| `data` | JSON and TOML files as the Luau source of a ModuleScript |
| `config`, `home` | `rxk.json`; trust, pairings and state outside the repository |
| `compile`, `builds` | Runs one approved build with a timeout; one build at a time per checkout, reused while inputs and output are unchanged |
| `trace` | Where a source or output file ends up, or why it does not |
| `mcp` | MCP tools over stdio; a client of the daemon like the CLI |
| `target` | One task per place and the only owner of its state; every operation runs here in order |
| `server`, `protocol` | Handshake, limits, message types; routes each window to its target |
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

## A place reopened without saving

Studio then shows scripts that are older than the last verified sync. Read plainly, each one looks like a developer's edit. So whenever a version leaves the ownership record, rxk appends its path, class and digest to a file next to the state file. When a different Studio session is selected, rxk reads that file, and a script that still holds one of those versions is brought up to date, or removed if the checkout no longer has it. Content rxk never wrote still blocks.

This ends with the first sync of the session. After that, Undo and hand edits block as before, even when they restore a version rxk once wrote.

**Cost:** an old rxk version that a developer put back on purpose before the first sync is overwritten. The file is bounded at about two times 4 MiB, plus one write; beyond that the oldest versions are forgotten and block again. Versions written before this record existed are not in it.

## Several places

Each target is its own task with its own active checkout, generation, ownership and state file. They share three things, none of which can write to Studio: the content cache, the watchers and the build results.

```
packages/combat/out ─▶ one watcher, one read ─┬▶ lobby task (main)  ─▶ Lobby window
                                              └▶ match task (main)  ─▶ Match window
other checkout ─────▶ its own watcher ────────── nobody, until a target switches to it
```

- **Routing.** A window goes to the target with its place ID, else to the one it last used, else to the only target without a place ID. Otherwise the plugin shows a choice and nothing is written. A window has one target at a time and cannot send requests to another.
- **Fencing.** Every operation carries its target, and the plugin tracks generations per target.
- **Two graphs.** `dependsOn` orders builds. The project files alone decide where output lands. A package compiled for one location is refused, before any write, by a project that maps it elsewhere: rxk compares each absolute `TS.import` path with the mapped instances.
- **Scope.** The plugin reports only the instances a project maps, so unrelated content in a service is never listed or touched.

## Review of the brief

The core of the brief holds up: one writer, fencing, write-ahead state, readback, and blocking on doubt. These are the places where M0 departs from it or makes it more specific.

### Departures

| Brief | M0 | Why, and the cost |
|---|---|---|
| "First prove one **existing** ModuleScript updates" | A script that was already there is left alone until the developer takes it over from a preview. Only exact matches qualify. | Nothing proves who owns an existing script, and a wrong guess deletes someone's work. Ownership is recorded after the switch is verified, because undoing an interrupted first switch removes everything rxk owns. **Cost:** one extra click for a place already filled by Rojo. |
| Attach session, epoch, generation, operation ID and **revision** to every message | Session, place, epoch, generation and operation, compared as one value. No revision. | Generation rises on every attempt and operation is unique, so revision cannot reject anything the others accept. |
| Bounded channels | Watcher events merge into a set of changed paths instead | A full channel would lose events. A set only grows with distinct paths, and an operating system overflow forces a full rescan. |
| MCP tools take a target and paths | A sixth tool, `worktree_bind`, comes first | The brief wants each client tied to a checked directory, and stdio gives no reliable one. rxk resolves the directory again on every call, so a replaced worktree is refused. |
| Agents may request a switch | Agents can preview but have no tool to switch | Nothing needs it yet, and leaving it out is the simplest way to keep the developer in control. |
| "Approved build command" | A separate `rxk trust` command, not in the proposed CLI | It pins a digest of `rxk.json`, so a pulled branch cannot change a command that was already approved. **Cost:** one extra step, repeated when `rxk.json` changes. |

### Made more specific

| Brief | M0 |
|---|---|
| "Validate both peers" | Both sides prove they know the secret without sending it. Any local program can take the port while rxk is stopped, and it must learn nothing and be unable to send writes. |
| Unobserved compilation | Without `build`, rxk reports the build as unknown. With it, rxk is the only thing that runs the compiler, and ignores output events. |
| A temporarily missing root | A root that exists but holds no scripts is also treated as missing. Any removal waits for 300 ms of quiet and is then planned again. |

### Where rxk differs from Rojo on purpose

`tests/it/rojo.rs` compares the instances that rxk and Rojo 7.7.1 derive from the same projects. These cases differ:

| Case | Rojo | rxk |
|---|---|---|
| Two init files in one directory | Picks one | Blocks and names both |
| A project child and a file with the same name | Two instances | Blocks and names both |
| Hidden files and directories | Mapped | Ignored |
| A directory without scripts | An empty Folder | Left out |
| `package.json` and `tsconfig.json` inside `node_modules` | Mapped | Ignored, so a package that holds only types stays out of the game |
| Text, CSV and YAML inside `node_modules` | Mapped | Ignored |
| Unquoted keys and other loose JSON | Accepted | Blocks. Comments and trailing commas are fine |
| Numbers with 17 digits | The last digit can be off | Exact |
| A linked file outside the checkout | Followed | Blocks |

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

94 crates in total from 10 direct ones. 28 of them come with `rmcp`.

| Crate | Reason |
|---|---|
| tokio, tokio-tungstenite, futures-util | Sockets, timers and child processes on one thread; a maintained WebSocket |
| notify | Native file events. Version 8, because 9 needs a newer compiler than the pinned 1.90. |
| serde, serde_json | Messages, config and state |
| toml | TOML files. A hand-written parser would be larger than the rest of `data`. |
| blake3 | Same hash as Studio's `EncodingService`; portable build with no C or assembly |
| getrandom | Tokens and pairing codes |
| rmcp | The official MCP SDK, which the brief asks for. Only its server, macros and stdio features. **Cost:** the binary grew from 2.4 MB to 4.6 MB. |

Written by hand instead of adding a crate: argument parsing, Git porcelain parsing, plugin packaging, error types.

## Measurements

Apple M3 Pro, release build, 3,000 scripts, one run with nothing else running. **Except where a row says otherwise, the peer is a fake written in Rust, so no Studio time is included.** These are not comparable with Rojo figures. Studio figures come from [studio-checklist.md](studio-checklist.md) and were taken before M2.

`cargo test --release --test it -- --ignored measure --nocapture`

| Measure | Result |
|---|---|
| Save to write received, 100 edits | median 61 ms, p95 72 ms, max 128 ms |
| Burst of 50 files, all received | 71 ms |
| Daemon start to caught up after an offline edit, 10 restarts, without the plugin's retry wait of up to 3 s | median 198 ms, max 462 ms |
| First sync of 3,000 scripts | 272 ms |
| Six changed scripts between two 3,000-script checkouts | 6 writes |
| Save to verified in the Studio panel, 100 edits, four-script tree | median 39 ms, p95 55 ms, max 96 ms |
| Save to verified in the Studio panel, 100 edits, 3,000 scripts | median 68 ms, p95 84 ms, max 96 ms |
| Restart to verified in Studio after `kill -9`, 3,000 scripts, 16 restarts | 0.5 to 1.2 s |
| Applying 3,000 scripts inside Studio 0.751, plugin code only | 212 ms in nested folders, 164 ms in one folder |
| Snapshot of 3,000 scripts inside Studio | 31 to 43 ms |
| Six updates among 3,000 scripts inside Studio | 1.5 to 6 ms |
| Idle, no Studio connected, 20 s | under 10 ms CPU, 6 to 8 MB resident |
| `rxk mcp`, idle, 20 s | no measurable CPU, 6 to 8 MB resident |
| Binary | 5.2 MB |

## Known limits

- `sync_explain` matches a build input to outputs by name. Only the compiler knows which other outputs it affects, so the answer says so.
- Scripts, Folders and data modules only. YAML, CSV, text and model files outside `node_modules` block with their path. Properties and attributes are listed as not synced.
- One daemon on port 47880, and one Studio window per target. The plugin always uses that port.
- `rxk trust` approves `rxk.json`, not the project files it names. A project file can only place files from its own checkout, and only in services that rxk writes to.
- The import check reads the absolute paths that roblox-ts generates. Relative `require` calls are not checked.
- roblox-ts 3.0.0 refuses modules hoisted above the project directory, so npm workspaces cannot be compiled. pnpm workspaces and npm `file:` links are tested.
- Studio's Undo does not revert script text written through `UpdateSourceAsync` (seen in Studio 0.751). A save therefore adds no undo step. Undoing a switch brings back removed scripts and drops created ones but keeps the new text, so rxk remembers what it removed and blocks until the switch is redone.
- Changing a script's class, or a Folder into a script, creates a new instance and moves its children. References to the old instance are lost. It blocks if the old one has attributes or tags.
- A build that times out has its own process stopped, not processes it started. Call the compiler directly instead of through `npx` or `npm run`.
- Tested on macOS only. On Linux, notify may stop watching an output directory that was deleted and recreated quickly.
- Recovery from a watcher overflow is tested only at the unit level.

## What automated tests cannot show

The end-to-end test runs the real `Session`, `Tree` and `View` code with Lune's Roblox instances. A separate test draws the panel and clicks through it. Neither covers Studio's networking, script editor, undo history, playtests or rendering. Those were checked by hand, and what remains is listed in [studio-checklist.md](studio-checklist.md).
