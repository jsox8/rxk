# rxk

*Say the letters: "are-ex-kay".*

A lightweight, worktree-native sync tool for Roblox. Switch Git worktrees inside one open Studio window, and let AI agents check that their code really arrived.

> **Status: early, and not a [Rojo](https://rojo.space) replacement yet.** Worktree switching, project files, all script classes, two places at once and the agent tools have been checked in real Roblox Studio on macOS. Open items are in [the live checklist](docs/studio-checklist.md). Try it on a local place before you point it at real work.

## Compared with Rojo

| | rxk today | Rojo 7 |
|---|---|---|
| Sync all script classes, `init` files and folders | Yes | Yes |
| Read `.project.json` | The parts that place code | Yes |
| Set properties and attributes from project or meta files | Not yet | Yes |
| JSON and TOML files as ModuleScripts | Yes | Yes |
| YAML, CSV, text and model files | Not yet | Yes |
| Several places at once | Yes, from one service | Yes, one server each |
| Build, upload, sourcemap and syncback commands | No | Yes |
| Switch Git worktrees from the Studio panel | Yes | No |
| Tell an AI agent whether its edit really reached Studio | Yes, over MCP | No |

When rxk meets one of those files that it does not support yet, it stops and names the file instead of skipping it. Other files, such as Markdown, are ignored.

## Install

You need Rust 1.90 or newer and Git. rxk is developed and tested on macOS only.

```sh
cargo install --path .
rxk plugin build                  # writes dist/rxk.rbxmx
```

In Studio, open **Plugins → Plugins Folder**, copy `dist/rxk.rbxmx` into it and restart Studio. Allow the plugin's request to reach `127.0.0.1` if Studio asks.

## Set up a repository

Commit a `rxk.json` at the root of the checkout:

```json
{
  "target": "game",
  "project": "default.project.json"
}
```

- `project` is your existing Rojo project file. File names mean what they mean in Rojo.
- `placeId` (optional) limits syncing to that place.
- `build` (optional) makes rxk run your compiler. See [`examples/rxk.json`](examples/rxk.json) for roblox-ts, and do not run a second watcher on the same output.

Scripts that Rojo or anyone else already put in the place are never overwritten; see [Scripts that are already in your place](#scripts-that-are-already-in-your-place).

Without a project file, map directories yourself. Each `instance` is a Folder that must already exist in Studio:

```json
{
  "target": "demo",
  "roots": [{ "path": "demo", "instance": ["ReplicatedStorage", "RxkDemo"] }]
}
```

rxk reads `$path`, `$className`, nested projects, `globIgnorePaths` and `emitLegacyScripts`. It lists properties and other instances as "Not synced" and leaves them to you. Files below a class other than a service or Folder block with their path.

Then:

```sh
rxk trust                         # approve this rxk.json on this machine
rxk trust <checkout> ...          # only with "build": let these checkouts run it
rxk dev                           # leave running
```

`rxk dev` prints a pairing code. Enter it once in the rxk panel in Studio.

### Several places and shared packages

One `rxk dev` can serve every place in a monorepo. List them in `rxk.json`, as in [`examples/workspace.json`](examples/workspace.json):

```json
{
  "packages": {
    "combat": {
      "root": "packages/combat",
      "output": "out",
      "build": { "command": ["../../node_modules/.bin/rbxtsc", "--type", "package"], "inputs": ["src"] }
    }
  },
  "targets": {
    "lobby": { "project": "apps/lobby/default.project.json", "placeId": "100001", "dependsOn": ["combat"] },
    "match": { "project": "apps/match/default.project.json", "placeId": "100002", "dependsOn": ["combat"] }
  }
}
```

- A window connects to the target with its place ID. If none matches, the panel asks which target it is.
- Each target has its own worktree. Match can preview another worktree while Lobby stays on main.
- A shared package is built and read once, then goes to every place that uses it.
- Commands that change something need `--target <name>`.
- `rxk explain <file>` shows the package, instances, places and Studio windows a file belongs to, or why it is left out.

Paths in a package or its `build` are relative to that package; a target's `build` runs in its project file's directory. pnpm workspaces and npm `file:` links work. roblox-ts 3.0.0 itself refuses packages that npm workspaces hoist above the project.

## Use it

In the rxk panel, select a worktree to preview it, then press **Switch**. **Previous** returns to the last one at its current contents. Saving a file in the active checkout updates Studio; saving in any other checkout does not.

The same actions from a terminal:

```sh
rxk worktree list
rxk switch <checkout> --dry-run
rxk switch <checkout>
rxk switch --previous
rxk status --json
rxk sync --wait
rxk pause | resume | retry
```

### Scripts that are already in your place

If your place already holds the scripts, for example from Rojo, rxk leaves them alone until you hand them over. Stop the other tool first, because only one tool should write to a folder.

1. Select the worktree that matches your place. The preview counts items that are already there and identical.
2. Press **Show affected paths** and read the list. Those items are marked `=`.
3. Press **Switch and take over**. Studio's copies are not changed. From then on rxk updates and removes them like its own, so switching to a worktree without a script deletes it from Studio.

Only exact matches are taken over: same path, same class and same text. If anything differs, rxk names it and does nothing. In a terminal, `rxk switch <checkout> --dry-run` prints the list and the command that takes it over.

Exit codes: 0 success, 1 refused or failed, 2 wrong usage. `--json` works everywhere.

### AI agents

`rxk mcp` lets a coding agent check that its edit reached Studio instead of assuming it. Keep `rxk dev` running and add the server to your agent:

```sh
claude mcp add rxk -- rxk mcp
codex mcp add rxk -- rxk mcp
```

| Tool | What it does |
|---|---|
| `worktree_bind` | The agent says which directory it works in. Required first, and again after it moves. |
| `sync_ensure` | Builds if configured, syncs the named files and reads them back from Studio |
| `sync_status`, `sync_explain` | What Studio holds now; where a file ends up, or why it does not |
| `worktree_list`, `worktree_preview` | The worktrees, and what a switch would change |

With several places, `sync_ensure` and `worktree_preview` take a `target`; the others answer for all of them.

There is no tool for switching, pausing or approving builds. An agent working in another worktree gets `inactive_worktree` until you switch in the panel. `verified` means a build that rxk ran and Studio's contents both match; `output_verified` means only the contents were checked, because rxk did not run the compiler.

### When rxk blocks

rxk stops instead of guessing, and names the path.

| Message | What to do |
|---|---|
| Edited in Studio since the last verified sync | Undo the edit, or copy it into the file, then Retry. To discard it, delete the script in Studio and Retry. |
| Already exists in Studio, differs from this checkout, and rxk does not manage it | Make the file match Studio, or preview the worktree that does, and take it over. Otherwise rename, move or delete the instance in Studio, then Retry. |
| A switch was interrupted | Press Retry to restore the last verified checkout. |
| Came back after rxk removed it | You pressed Undo after a switch. Press Redo, or delete the script. |
| Managed directory is missing or has no scripts | Finish the build or restore the directory. Studio keeps its last good state. |
| Imports something that this project does not map | Map the package where the compiler expects it, or rebuild it. |
| rxk speaks another protocol | Build and install the plugin again after updating rxk. |

## Smoke test

This needs a new, unpublished local place.

```sh
cargo run --example fixture -- /tmp/rxk-demo
cd /tmp/rxk-demo/main
rxk trust && rxk dev
```

1. In Studio, create a Folder named `RxkDemo` in ReplicatedStorage. Pair the plugin.
2. Switch to **main**: `Balance` returns 100. Add a StringValue named `DesignerNote`.
3. Select **combat**. The preview shows 1 create, 1 update, 1 remove, 1 unchanged. Switch: `Balance` is 250.
4. Change `main/demo/Balance.luau` to 110. Studio stays at 250. Press **Previous**: 110, and `DesignerNote` is untouched.
5. Switch to **combat**, stop `rxk dev`, change combat's `Balance` to 275, start it again. Studio reaches 275 with no click.

## Go back to Rojo

rxk never changes your Rojo project, branches or installed plugins.

1. Press **Pause**, then stop `rxk dev`.
2. Delete `rxk.rbxmx` from the Plugins folder and restart Studio.
3. Delete the managed Folder in Studio, or reopen the place without saving.
4. Run `rojo serve` and connect as before.

Never let Rojo and rxk write to the same Folder at the same time. To remove all of rxk's local data, delete `~/Library/Application Support/rxk`.

## Develop

```sh
rokit install
./check.sh
```

[CLAUDE.md](CLAUDE.md) holds the principles, standards and milestone state. [docs/architecture.md](docs/architecture.md) holds the design review.

## License

[MIT](LICENSE)
