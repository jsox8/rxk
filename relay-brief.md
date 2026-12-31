# Relay · Claude Code implementation brief

**First release goal** — Pick a Git worktree inside Roblox Studio, preview its entire managed script tree in the same open place, then switch back to the latest version of the previous worktree. Keep the plugin connected throughout. After a daemon restart, recover the last verified checkout and catch up without another save or click.

Relay is a working name. Build the local sync service in Rust and the Studio plugin in native Luau. Keep the current Rojo workflow available for rollback. Only one tool should write a managed subtree at a time.

## Start here

Implement M0a and M0b in order. Both belong to the first milestone. Inspect the repository, toolchain pins and existing dev commands, give a short plan and proceed to implementation. In an empty repository, initialise a Rust project and a disposable test fixture. Use a separate temporary Git repository to test real linked worktrees. Preserve the developer’s checkout, branches and installed plugins. Provide a local plugin build and installation instructions.

Target Apple Silicon macOS first and keep Windows paths portable. Use a local test place with no live data access. Do not publish or run this experiment against a shared Team Create session. The first release switches all supported scripts and folders under approved roots. World geometry, terrain, manually placed objects, arbitrary properties, the open file and live playtest state stay outside Relay’s ownership.

## The first demo · one window, two worktrees

Use a dedicated, initially empty `ReplicatedStorage.RelayDemo` folder in a disposable place. Explicitly map a relative `demo/` folder in each checkout to this root. Create the following fixture with direct Luau, then repeat the value change with a real roblox-ts output. All values are test data.

|Managed file  |Main checkout  |Combat checkout|
|--------------|---------------|---------------|
|`Balance.luau`|`return 100`   |`return 250`   |
|`Shared.luau` |`return "same"`|`return "same"`|
|`Legacy.luau` |Present        |Absent         |
|`Crit.luau`   |Absent         |Present        |

1. Open the test place in Edit mode first. Start `relay dev`, pair once, and select the main checkout. Verify three scripts. Add a manually authored sibling called `DesignerNote` in the root. Relay must leave it alone.
2. In the plugin, select Combat. The preview should show 1 create, 1 update, 1 removal and 1 unchanged. Click Switch. Confirm that Balance is 250, Crit exists, Legacy is absent and Shared retains its instance identity. The Studio window and plugin connection stay open.
3. Edit Balance to 110 in the inactive main checkout. Studio must still show 250. Choose Previous. Confirm 110, restored Legacy, no Crit and an untouched DesignerNote. Previous resolves the checkout’s latest valid state, never an old cached copy.
4. Switch to Combat again. Stop the daemon, edit Combat’s Balance to 275 while disconnected, then restart. Studio must show Combat at 275 without another click, reconnect prompt or file save. Check that a delayed Main update cannot change it.
5. Repeat the round trip from the CLI with the plugin open. Both interfaces display the same verified checkout and revision. No command switches Git branches, stashes, merges, cleans output directories or changes editor focus.

## M0a · One reliable connection

Build a single Rust executable with a small number of modules. Use Tokio, bounded channels, notify, Serde, JSON and one maintained WebSocket implementation. Keep the state transition logic independent of networking so tests can drive it using a fake Studio peer. A single task per target serialises requests from watchers, CLI, plugin and later MCP.

- **Connection.** Have the plugin open one outbound WebSocket via `HttpService:CreateWebStreamClient` to a fixed loopback endpoint. Pair explicitly, validate both peers and the protocol version, restrict origins and limit payload sizes. Store trust settings outside the worktree and game. No arbitrary shell, arbitrary Luau execution or publish endpoint. Starting another checkout never creates another listener.
- **Target.** Pair an approved repository, logical target and managed roots with a unique edit session. Check place identity and Edit mode before each write. For local places reporting ID zero, pair explicitly for that open session and retain that identity across daemon restarts. A new ambiguous window requires a new choice. Invalidate pending operations on place change.
- **Recovery.** Use one retry loop with jitter and a delay capped at 3 seconds. Pause survives reconnects. Persist the last verified checkout, manifest and any pending switch in a small local state file using atomic replacement. On reconnect compare the desired state, the last verified state and the actual editor state. Matching content needs no write. A divergent Studio edit blocks the affected operation. Never fall back to Main silently.
- **Readback.** Use `ScriptEditorService:UpdateSourceAsync` with an old-content check in the callback. Verify using `GetEditorSource`. Compare canonical UTF-8 with LF line endings. Test Rust BLAKE3 and Studio `EncodingService:ComputeStringHash` on the same fixtures before exchanging digests. Full strings suffice for the first test. Confirm paths, classes and expected absences too.
- **File changes.** Watch managed directories, account for atomic saves and coalesce repeated edits to a path. Read only affected files during steady state. Reconcile on restart or watcher overflow. A missing root during a rebuild is an error, never an empty project.

First prove one existing ModuleScript updates and recovers after a disconnect. Continue into M0b with that same transport.

## M0b · Switch worktrees from Studio

### Native plugin interface

One Relay toolbar button toggles a compact dockable widget built with `Plugin:CreateDockWidgetPluginGuiAsync`. Use a stable widget ID and native controls. Closing the panel leaves sync running. No UI framework or separate browser.

|Area     |What the developer sees                                                                                                      |
|---------|-----------------------------------------------------------------------------------------------------------------------------|
|Header   |Place, active checkout, connection state, last verified revision                                                             |
|Worktrees|A selectable list with branch or detached commit, short path, dirty indicator, build status and an unmistakable active marker|
|Preview  |Source and destination, counts for create/update/remove/unchanged, expandable affected paths and any blocking conflict       |
|Actions  |**Switch**, **Previous**, **Refresh**, **Pause/Resume** and **Retry** on failure                                             |
|Progress |Preparing, checking, applying, verifying, then active. A failure shows the affected path, reason and recovery action.        |

Selecting a row previews only. Keep the old active marker until verification succeeds. Disable duplicate requests and switching during playtests, pause, disconnection or recovery. A failed build leaves the previous state available. Use text alongside colour. All routine switching must work without touching the terminal.

### Discovery and isolation

Run `git worktree list --porcelain -z` and resolve canonical repository and checkout paths with `git rev-parse`. Support Git, Claude Code and Codex worktrees, detached HEADs, spaces and uncommitted edits. Use an opaque checkout ID tied to its registration. A branch name or commit alone cannot identify a checkout. Revalidate identity after a move, removal or path reuse. Exclude nested checkouts from the parent watcher.

Discovery is read-only. Preparing dependencies or running a compiler requires a trusted checkout and approved build command. Keep output, incremental caches, diagnostics and source mappings separate per checkout. Start compilers on demand. Background checkouts may build and report errors. Only the active checkout may send ordinary live edits. If it disappears, pause with the last good Studio state intact.

### One switch operation for every interface

1. **Prepare.** Resolve the selected checkout and target. Build if needed. Freeze a complete desired manifest of relative instance path segments, class and source digest. Include uncommitted edits and branch-only files. A broken build, ambiguous sibling name, missing runtime or unsupported mapping blocks activation.
2. **Preview.** Compare the destination manifest against verified Studio state. Preview the whole managed tree. Include removals even when the destination has no corresponding file. Bind the preview to the source revision, destination manifest and session. Recompute and refresh an outdated preview before writing.
3. **Transfer.** Take the target’s exclusive switch lock, drain in-flight edits and suspend ordinary live writes. Recheck the editor baseline and destination. Assign a fresh generation for this attempt. Attach session, daemon epoch, generation, operation ID and revision to every patch and reply. Reject late messages on both sides. Record the pending transition before mutating.
4. **Apply.** Preflight every affected path. Create parents first, update existing scripts in place and remove obsolete owned descendants last. Only remove verified, unchanged Relay-owned instances without unmanaged descendants. Never clear a whole root. Block ambiguous ownership or unapproved class replacement. Use a single Studio undo recording where supported and retain before-images for recovery.
5. **Verify.** Read back affected content and structure. Commit active and previous checkout IDs together only after a matching success response. Release the lock and reconcile new changes from the winner. Even a zero-write switch must transfer ownership and invalidate old updates.
6. **Recover.** On partial failure cancel the recording where possible, verify restoration and restore only known Relay changes that have not been edited since. If either peer dies or the reply is lost, compare the live tree with the recorded before and after states. Finalise a fully applied destination or resume a proven original. Mixed or uncertain state stays paused with details. Never claim success on a timeout.

### Proposed CLI

Here `wt-combat` stands for an example ID returned by the list command.

```sh
relay dev
relay worktree list
relay status --json
relay switch wt-combat --dry-run
relay switch wt-combat
relay switch --previous
relay sync --wait
```

The plugin and CLI use the same daemon API. Test CLI switching while the panel is open and the inverse. Reject competing requests with a clear busy result. Never change active worktrees solely because a terminal, editor or agent changed directories.

### M0 acceptance tests and deliverables

|Test                                                            |Required result                                                                              |
|----------------------------------------------------------------|---------------------------------------------------------------------------------------------|
|Round trip and offline edit                                     |All five demo steps pass in a single window.                                                 |
|Failed compilation or disappearing output root                  |No Studio mutations. The last good state stays visible.                                      |
|Studio edit after preview, unknown child or duplicate names     |Block before destructive changes and identify the conflict.                                  |
|Late patch, delayed acknowledgement or simultaneous switch      |Only the winning generation can change state. Test switching between identical checkouts too.|
|Disconnect halfway through apply                                |Recover a verified state or pause explicitly. No silent mixture of checkouts.                |
|Second window, play mode, paused sync or removed active checkout|No unintended writes or automatic reassignment.                                              |

Deliver Rust source, Luau plugin source, a reproducible plugin build, example configuration, disposable Git fixture and a short README. Run formatting, lint and automated tests. Report exact results and any pending real Studio checks separately. Include an install, smoke test and rollback procedure. If Studio is unavailable, complete both M0 slices against a fake peer and provide the live checklist. Stop after M0 for review.

## M1 · Give Claude Code and Codex a reliable answer

Expose the same Rust operations through `relay mcp` over stdio. Both clients attach to one already-running daemon. Keep logs on stderr. If the daemon is down, return a clear status so the agent can restart the workspace’s documented dev command through its normal terminal. A disconnected Studio plugin should recover on its own. Use the official Rust MCP SDK with the required features only. Scope each client to a verified checkout ID. A client’s MCP process can start in the main checkout while the agent edits a linked worktree. Resolve and check the actual task directory at registration. Rebind explicitly after a checkout change. Never assume the daemon, agent and MCP process share a current directory.

|Proposed tool                          |Contract                                                                                                                                                                                                                         |
|---------------------------------------|---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|
|`worktree_list()`                      |Show checkout IDs, dirty state, build status and which target is active.                                                                                                                                                         |
|`worktree_preview(target, checkoutId)` |Return the same read-only change plan as the widget. Agents may request a switch. Keep the developer in control of their session through the widget unless they have explicitly delegated switching.                             |
|`sync_status(target)`                  |Report checkout, place, session, compiler state, latest desired and verified revisions, pending paths and last error.                                                                                                            |
|`sync_explain(path)`                   |Trace a source or output path to its consumers. Report ambiguity explicitly.                                                                                                                                                     |
|`sync_ensure(target, paths, timeoutMs)`|Reconcile named outputs, retry a broken connection and wait for verification. Return exact results per target or a bounded failure. Respect Pause and return `inactive_worktree` for a background agent. Never switch implicitly.|

Build freshness applies from the first TypeScript switch in M0. An agent may call immediately after saving a TypeScript file while yesterday’s Luau still exists. For the first verified TypeScript workflow, use a configured, serialized build with a checked exit status, then reconcile the emitted files. Do not run a competing build beside a watcher writing the same directory. Discard results if inputs changed mid-build. Measure the existing watch path with and without `--writeOnlyChanged`. Later, prototype a version-specific persistent Node worker only if measurements justify it. It should return build ID, diagnostics and emitted files for the exact inputs. Preserve project transformers and direct Luau support. A quiet filesystem alone cannot prove build success. If compilation is unobserved, report `output_verified` with `build_unknown`. A compile error must never look like a successful TypeScript update. Unchanged output after a proven build is a valid no-op.

Example response, illustrative only

```json
{
  "target": "match",
  "placeId": "100002",
  "workspace": "game/worktrees/combat",
  "worktreeId": "wt-combat",
  "generation": 5,
  "session": "studio-1",
  "epoch": "run-8",
  "revision": 42,
  "build": "succeeded",
  "state": "verified",
  "paths": ["ReplicatedStorage.TS.Balance"],
  "writes": 1
}
```

Use Roblox’s built-in Studio MCP for tree inspection, console output and playtests. Its Studio IDs and Relay’s session IDs are separate. Verify the selected window before testing. Syncing edit-time source does not reload code already running in a playtest.

**M1 exit test.** From an actual MCP client request verification with a broken TypeScript build, then fix it and repeat. Prove the first call reports the failure and the second returns the exact verified revision. Repeat with valid unchanged output and show zero writes. Request sync from an inactive worktree and verify that the active preview stays unchanged.

## M2 · Handle the actual roblox-ts workspace

Keep each place’s existing `.project.json` authoritative for mapping. The compiler uses this information to resolve imports. Avoid maintaining a second copy of the Roblox tree. Replace M0’s explicit fixture mapping with a reader for the subset used by the fixtures. Use Rojo as a reference in compatibility tests. The native sync process should run independently of `rojo serve`.

Keep a build graph for package dependency order and a separate deployment graph for where each output lands. Reuse package output only when import and runtime mappings are compatible across targets. A proposed workspace file for two places and a shared package follows. IDs are examples. Each place’s project maps the shared output to its intended location.

```json
{
  "packages": {
    "combat": { "root": "packages/combat", "output": "out" }
  },
  "targets": {
    "lobby": {
      "project": "apps/lobby/default.project.json",
      "placeId": "100001",
      "dependsOn": ["combat"]
    },
    "match": {
      "project": "apps/match/default.project.json",
      "placeId": "100002",
      "dependsOn": ["combat"]
    }
  }
}
```

- Resolve relative paths from their declaring file. Support `$path`, service nodes, nested folders, `.lua`, `.luau`, server/client suffixes and directory init scripts. Check `emitLegacyScripts`, excludes and metadata. Report unsupported mappings by path before touching the affected subtree.
- Test a real import through `rbxts_include`, scoped packages and pnpm symlinks in both places. Support a prebuilt dependency tree initially and flag missing or changed dependencies. Never treat every item in `node_modules` as a game asset.
- Watch canonical output directories once. Preserve logical mappings separately. For the same checkout and compatible artifact, read a change to Combat once and route it to both subscribed places. A target previewing another checkout must never receive that change. A lobby-only edit should cause zero match writes. Provide `relay explain <file>` to show the resolved package, instance paths, target sessions and exclusions.
- Key workspace identity by canonical checkout root, including Git worktrees. Allow only one active writer per Studio target. Require an explicit handover when two checkouts claim the same place. Reconcile before the new writer proceeds.
- Extend the fixture’s folder and ModuleScript support to all supported script classes under approved roots. Only remove instances whose ownership and unchanged baseline are proven. Preview uncertain renames, class changes and deletes. A temporarily missing output folder during a rebuild must never wipe a subtree.
- Keep the TypeScript source authoritative. Never reverse-sync generated Luau into TypeScript. Avoid running Rojo and Relay as simultaneous writers to a managed root.

**M2 exit test.** Open Lobby and Match together. Edit shared code with one place offline, change a lobby-only file, then reopen Match. Check final contents in both. Repeat with a second worktree claiming Match and verify no writes cross checkouts.

## Performance and cut line

Measure source save to compiler completion, emitted file event to Studio readback, and server restart to verified recovery separately. Use the same machine, place, compiler settings and independent Studio observer for a Rojo comparison. Record median and p95 across 100 warm edits, plus cold startup, a burst of 50 files and 10 restarts. Report CPU at idle, file reads, bytes sent and actual Studio writes. For switches, time build preparation separately from the click to verified activation. Test two 3,000-script checkouts with six changed sources and verify only six source writes. No speed claims before measurements.

Initial engineering targets are under 100 ms p95 from a small emitted edit to readback and under 5 s to recover a paired local session after the server becomes available. Validate both targets on the development machine. A warm edit should read the changed file only, with no full-tree scan. Watch parent directories for atomic replacements, debounce short bursts and rescan an affected root on watcher overflow. Skip identical content.

Defer dedicated Studio pools, queued playtests, combined branch previews, a replacement compiler, full model and terrain syncing, two-way source editing, publishing, dashboards and embedded AI. The first milestone uses one Studio window and one daemon.

## Reference material

- roblox-ts project mapping and imports and compiler options
- Rojo project format and script mapping
- Rojo reconnect behaviour and RojoHub’s place routing and MCP
- Studio plugin networking, WebStreamClient and ScriptEditorService
- Built-in Studio MCP, Rust MCP SDK and Rust file watching
- Studio dockable widgets, Studio undo recording and Studio hashing
- Git worktree discovery, Claude Code worktrees and Codex worktrees
- Roblox file workflow and collaboration guidance
