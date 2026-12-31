# rxk

A [Rojo](https://rojo.space) alternative for syncing code into Roblox Studio, in early development. What it adds is Git worktrees: switch between them inside one open Studio window, with a preview first and a check afterwards.

> **Status: early, and not a Rojo replacement yet.** Worktree switching works in real Roblox Studio on macOS, and all automated tests pass. Only ModuleScripts and Folders sync so far. Open items are in [the live checklist](docs/studio-checklist.md). Try it on a local place before you point it at real work.

## Compared with Rojo

| | rxk today | Rojo 7 |
|---|---|---|
| Sync ModuleScripts and folders | Yes | Yes |
| Server scripts, client scripts and `init` files | Not yet | Yes |
| Read `.project.json` | Not yet, uses `rxk.json` | Yes |
| JSON, TOML, CSV, text and model files | Not yet | Yes |
| Several places at once | Not yet | Yes, one server each |
| Build, upload, sourcemap and syncback commands | No | Yes |
| Switch Git worktrees from the Studio panel | Yes | No |

When rxk meets a script, data or model file it does not support yet, it stops and names the file instead of skipping it. Other files, such as Markdown, are ignored.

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
  "target": "demo",
  "roots": [{ "path": "demo", "instance": ["ReplicatedStorage", "RxkDemo"] }]
}
```

- `path` is a directory of `.luau` or `.lua` ModuleScripts. Subdirectories become Folders.
- `instance` is a **Folder that must already exist in Studio**. It can be empty. Scripts that Rojo or anyone else put there are never overwritten; see [Scripts that are already in your place](#scripts-that-are-already-in-your-place).
- `placeId` (optional) limits syncing to that place.
- `build` (optional) makes rxk run your compiler. See [`examples/rxk.json`](examples/rxk.json) for roblox-ts, and do not run a second watcher on the same output.

Then:

```sh
rxk trust                         # approve this rxk.json on this machine
rxk trust <checkout> ...          # only with "build": let these checkouts run it
rxk dev                           # leave running
```

`rxk dev` prints a pairing code. Enter it once in the rxk panel in Studio.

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

### When rxk blocks

rxk stops instead of guessing, and names the path.

| Message | What to do |
|---|---|
| Edited in Studio since the last verified sync | Undo the edit, or copy it into the file, then Retry. To discard it, delete the script in Studio and Retry. |
| Already exists in Studio, differs from this checkout, and rxk does not manage it | Make the file match Studio, or preview the worktree that does, and take it over. Otherwise rename, move or delete the instance in Studio, then Retry. |
| A switch was interrupted | Press Retry to restore the last verified checkout. |
| Came back after rxk removed it | You pressed Undo after a switch. Press Redo, or delete the script. |
| Managed directory is missing or has no scripts | Finish the build or restore the directory. Studio keeps its last good state. |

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
