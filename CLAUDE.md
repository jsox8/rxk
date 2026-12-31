# rxk

A local Rust service and a native Luau plugin that keep one open Roblox Studio place in step with a chosen Git checkout. The goal is a Rojo alternative for live syncing, with Git worktrees built in. `relay-brief.md` is the specification. `docs/architecture.md` explains the design and its trade-offs.

## Commands

| Task | Command |
|---|---|
| Everything that must pass | `./check.sh` |
| Rust tests, one area | `cargo test --test it recovery::` |
| Real roblox-ts build (npm download) | `cargo test --test it -- --ignored roblox_ts` |
| Latency figures, fake Studio | `cargo test --release --test it -- --ignored measure --nocapture` |
| Build the plugin | `cargo run -- plugin build` |
| Disposable worktree fixture | `cargo run --example fixture -- <new directory>` |

`rokit install` provides Lune, StyLua and selene.

## Architectural principles

1. **One writer.** One `Target` task owns all state. The watcher, CLI, plugin and any later MCP client send it messages and never mutate anything themselves.
2. **Decide, then act.** `plan.rs`, `manifest.rs` and `protocol.rs` do no I/O. Every decision about what to write or refuse can be tested without a network or Studio.
3. **Only touch what rxk created.** Ownership is a persisted manifest. rxk never overwrites or removes an instance unless it owns it and it is unchanged. An instance that already existed becomes owned only when the developer takes it over from a current preview and it matches the checkout exactly.
4. **Write ahead, read back.** The pending transition is on disk before Studio is asked to change. Success means matching content was read back, never that a message was sent or a timer ran out.
5. **Fence every message.** Session, place, daemon epoch, generation and operation must all match, on both sides.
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
| **M1** MCP server for agents | Not started |
| **M2** Several places, all script classes, monorepo mapping | Not started |

M0 stops here for review. Do not start M1 without the developer's go-ahead.

Where later milestones attach:

- **MCP** becomes another client of the existing daemon, using the same `Request` enum as the CLI.
- **More places** become more `Target` tasks keyed by target name; state files are already per repository and target.
- **More script classes** extend `Class` in `manifest.rs`, the filename mapping in `scan.rs` and nothing in the protocol.
