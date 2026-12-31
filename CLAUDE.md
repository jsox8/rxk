# rxk

A local Rust service and a native Luau plugin that keep one open Roblox Studio place in step with a chosen Git checkout. The goal is lightweight, worktree-native sync that AI agents can verify. Rojo is the compatibility reference, not the pitch. `relay-brief.md` is the specification. `docs/architecture.md` explains the design and its trade-offs.

## Commands

| Task | Command |
|---|---|
| Everything that must pass | `./check.sh` |
| Rust tests, one area | `cargo test --test it recovery::` |
| Real roblox-ts builds (npm download) | `cargo test --test it -- --ignored roblox_ts monorepo::` |
| Same mapping as Rojo | `cargo test --test it -- --ignored rojo::` |
| Latency figures, fake Studio | `cargo test --release --test it -- --ignored measure --nocapture` |
| Build the plugin | `cargo run -- plugin build` |
| Disposable worktree fixture | `cargo run --example fixture -- <new directory> [--places]` |

`rokit install` provides Lune, StyLua, selene and Rojo. Rojo is only a reference in tests.

## Architectural principles

1. **One writer.** One `Target` task per place owns all of its state. The watcher, CLI, plugin and MCP clients send it messages and never mutate anything themselves.
2. **Decide, then act.** `plan.rs`, `manifest.rs`, `data.rs` and `protocol.rs` do no I/O. Every decision about what to write or refuse can be tested without a network or Studio.
3. **Only touch what rxk created.** Ownership is a persisted manifest. rxk never overwrites or removes an instance unless it owns it and it is unchanged. In a newly selected window, content rxk wrote earlier counts as unchanged until the first sync. An instance that already existed becomes owned only when the developer takes it over from a current preview and it matches the checkout exactly.
4. **Write ahead, read back.** The pending transition is on disk before Studio is asked to change. Success means matching content was read back, never that a message was sent or a timer ran out.
5. **Fence every message.** Target, session, place, daemon epoch, generation and operation must all match, on both sides.
6. **Missing is not empty.** An absent or script-free output root is an error. Removals wait for the filesystem to go quiet.
7. **Blocked beats wrong.** When state is uncertain, stop, name the path and offer Retry. Never fall back to another checkout.
8. **Checkouts are identified by Git registration**, not by path, branch or commit.
9. **Trust lives outside the repository.** `rxk.json` can ask for a build command; only `rxk trust` on this machine can allow it. There is no endpoint for running shell commands, running Luau or publishing.
10. **The plugin stays small.** It hashes, applies, verifies and displays. Mapping, diffing, Git and builds stay in Rust.

## Engineering standards

- No comments, docstrings or doc comments. The one exception is a single short line for a constraint that a reasonable change would break and that nothing else in the code reveals.
- No `unsafe`. Clippy runs with warnings denied. Rust is formatted by rustfmt and Luau by StyLua; Luau modules are `--!strict`.
- A new dependency needs a reason in `docs/architecture.md`.
- Errors that a developer can see are a `Problem`: code, message, affected paths, next action.
- Plugin modules take a `host` table. Only `Host.luau`, `View.mount` and `Main.server.luau` may touch Studio services, so the rest runs under Lune.
- A change to a guard needs a test that fails without the guard.
- Test Git behaviour against real linked worktrees in a temporary directory, never against this repository.
- Bump `PROTOCOL` in both `src/protocol.rs` and `plugin/src/Session.luau` when a message changes incompatibly.
- Do not say something works in Roblox Studio unless it was run there. Record live results in `docs/studio-checklist.md`.
- Do not quote speed figures without the command that produced them.

## Milestones

| Milestone | State |
|---|---|
| **M0a** One ModuleScript updates and recovers after a disconnect | Done; checked live in Studio on 31 December 2026 |
| **M0b** Switch worktrees from Studio | Done; demo checked live in Studio on 31 December 2026; open items in `docs/studio-checklist.md` |
| **M1** MCP server for agents | Done; exit test checked live in Studio with real roblox-ts on 31 December 2026 |
| **M2** Several places, all script classes, monorepo mapping | Done; exit test checked live in Studio with two unpublished places on 31 December 2026; open items in `docs/studio-checklist.md` |
| **M3** CI and stability | CI runs `check.sh` and the real roblox-ts builds on every push; open items in `docs/studio-checklist.md` |
| **M4** Data files, models and properties | In progress. JSON and TOML are done and match Rojo's output. Text, CSV, properties and models are next and need a plugin change. |
| **M5** Faster TypeScript builds | Measure on a real project first. Build only what the figures justify. |
| **M6** Studio pooling and automated testing | Last; nothing else depends on it |

The build, upload, sourcemap and syncback commands are not planned yet.
