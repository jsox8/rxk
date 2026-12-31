# Live Studio checklist

Items that automated tests cannot cover. Use a new, unpublished local place with no live data access and no Team Create. Set up the fixture and pair the plugin as described in the README's smoke test.

Record the date, Studio version and result next to each item.

## Checked so far

31 December 2026, Studio 0.751.0.7511608, macOS, unpublished local place. The plugin was installed from the Plugins folder and driven with real clicks and typing in throwaway windows. Items marked † ran the plugin's own modules through Studio's command tool instead.

- [x] The plugin loads with no errors, connects to `127.0.0.1:47880` and pairs by typing the code.
- [x] The five demo steps pass in one window: exact preview counts, stable identity, an inactive edit held back, and recovery with no click after `kill -9`.
- [x] A switch from the CLI updates the open panel.
- [x] Undo after a switch blocks and names the script. Redo clears it.
- [x] During Play the panel says so, the CLI and panel refuse to switch, only one connection exists, and a file saved meanwhile arrives after Stop.
- [x] A second window reuses the pairing after a fresh Studio start, receives nothing, and takes over only when "Use this window" is clicked.
- [x] 100 saves, timed by an observer in Studio with a four-script tree: written median 34 ms, p95 44 ms, max 91 ms; shown as verified in the panel median 39 ms, p95 55 ms, max 96 ms.
- [x] 100 saves in a 3,000-script tree: written median 59 ms, p95 71 ms, max 84 ms; shown as verified in the panel median 68 ms, p95 84 ms, max 96 ms. The target is p95 below 100 ms.
- [x] An unused window says so, and its take-over button is visible without scrolling in a small panel.
- [x] A window with another place receives nothing until its take-over button is clicked. The remembered worktree is then written at once, without a preview.
- [x] Take over: a place opened with three matching scripts lists them, and the button appears only after "Show affected paths". After the click nothing in Studio changed. A save then updated one script, and a switch updated, removed and created the right ones. The two kept scripts had their original identity throughout.
- [x] First sync of 3,000 scripts, about 5 MB: 1.6 s. Switch with six differences: 0.9 s and exactly six writes.
- [x] `kill -9` during a switch that rewrites 3,000 scripts, 10 times: always fully one checkout or the other. All 16 restarts, including six after the switch had finished, recovered in 0.5 to 1.2 s.

- [x] † Studio's BLAKE3 matches Rust for empty, short, Unicode and 199,999-character input.
- [x] † Create, update and remove apply together. `Shared` and `Balance` keep their identity and `DesignerNote` is untouched.
- [x] † With a script open in the editor, an update shows in the tab. Unsaved typing blocks the update and is kept.
- [x] † A failure midway restores every script, with the tab open or closed. Cancelling the recording is not enough by itself; rxk's own before-images put the text back.
- [x] † Undo after a switch reverts created and removed scripts but **not** updated text. Redo restores the switched state. rxk was changed to block in between.
- [x] † A save adds no undo step, so Undo still reverts the developer's own last edit.
- [x] † Applying works while another undo recording is open.
- [x] † Play sets edit mode off and Stop sets it back on, with a signal each time. A write during Play is refused.
- [x] † 3,000 scripts apply in about 0.2 s, nested or in one folder.

## Before testing

Open Studio windows one at a time and wait for each to finish loading. On 31 December 2026, two windows launched together were followed by one of them logging out the shared Studio sign-in, and every open window then received 401 errors.

## Still open

- [ ] Retry sits directly under the message, and the take-over button names the worktree it will write.
- [ ] The toolbar button toggles the panel, and closing it leaves sync running.
- [ ] The panel's position is remembered after a restart.
- [ ] Text is readable in the light theme.
- [ ] Reinstalling the plugin while Studio is open leaves no second connection.
- [ ] Run, and Test with a local server, behave like Play.
- [ ] After sleep and wake, the plugin reconnects within a few seconds.
- [ ] Opening another place in the same window needs a new choice.
- [ ] A real roblox-ts project with `build` configured.
- [ ] The README's rollback steps leave no rxk instances or plugin behind.
