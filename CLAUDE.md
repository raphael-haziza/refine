# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

Refine is a Windows tray app for writing AI prompts, and only that; it must stay extremely lightweight (Rust, raw
Win32 through `windows-sys`, plus `serde_json`). It should feel like an instant, quietly futuristic co-assistant.
`README.md` has the shortcuts and the provider setup.

## Commands

Run from `app/`:

```powershell
cargo test                                  # offline unit tests
cargo test win_ctrl_chord                   # one test
cargo test -- --ignored live_ --nocapture   # one real request per provider (paid, or on the subscriptions)
cargo test --release -- --ignored preview_frames   # raw indicator frames to %TEMP%\refine_frames.rgb
cargo clippy
cargo build --release
```

- The owner's daily copy runs from `app/target/release/refine.exe` (also its autostart path), so a release build
  fails with "Access is denied" while it is running. To only check that a release build compiles, set
  `CARGO_TARGET_DIR` to another folder. Stop the running copy only if you started it, or after asking.
- `refine.exe --demo-bar` shows the bar for 2 s without taking focus and skips the single-instance check: use it to
  check the bar's look.
- Never send synthetic keys or clicks to test the app. Limit captures to Refine's own window and delete them after.
- The code is hand-formatted with long lines; don't run `cargo fmt` over it.
- Failures are logged to `%TEMP%\refine.log`, some with window titles. Successes are not logged.

## Architecture

`main.rs` starts everything and routes the main window's messages. A rewrite goes `hotkey` (keyboard hook, Win+Ctrl
then a letter: `Action`) -> `job` (from selection to paste, and undo) -> `provider` (who answers) -> back to `job`.
`clipboard` reads and replaces another app's selection, `indicator` draws the dots, `bar` is the instruction bar,
`tray` the icon and menu, `win` the shared Win32 helpers and the `WM_APP_*` messages.

**Threads.** The main thread owns the job, bar and tray state (thread-locals reached through `job()`, `bar()`,
`tray()`). The keyboard hook, the indicator and each request have their own threads and talk to the main thread with
`post`/`post_box`. Never pump messages or make a call that re-enters a window procedure inside one of those closures:
the `RefCell` would be borrowed twice. Waits on the main thread use `clipboard::wait()`, not a plain sleep, because
other apps block on us while we own the clipboard. The bar's `morph` and `settle` do pump messages: the bar can be
closed or replaced while they run.

**Pasting safely.** `job::deliver` pastes only when the original window is in front and the selection, copied again,
is unchanged; otherwise the result waits for the window (10 minutes) or goes to the clipboard. The user's clipboard is
always put back. Undo sends Ctrl+Z only if nothing was typed there since (`PASTED_IN`, kept by the hook); otherwise
the original text goes to the clipboard. Terminals get Ctrl+Insert, because Ctrl+C would interrupt them.

**Shortcut.** It fires when the first of Win and Ctrl comes up, and keys pressed before both were down don't matter:
the owner rolls from Ctrl+C into Win with Ctrl still held.

**Providers.** `http` sends API-key requests in Anthropic's or OpenAI's format; `tool` runs a subscription through the
vendor's own signed-in command-line tool and never touches the login. A tool takes about a second to start, so
`provider::prepare` starts it when Win+Ctrl is pressed and `release` stops it if no request follows. A provider is
adopted only after a test request works, and a failing one is never silently replaced by another. The choice is in
`HKCU\Software\Refine`, keys in Credential Manager (`Refine/<name>`); `REFINE_ANTHROPIC_KEY` is still read as the
Anthropic key. To add one: a row in `ALL`, its route in `Provider::api`, and its key prefix in `recognise`.

**Instruction bar.** Replies start with `@answer` or `@apply` on their first line; `custom.txt` defines this contract
and `split_marker` parses it. An answer streams into the bar; an edit closes the bar at once and continues as a normal
job. A missing marker is always shown as an answer, never pasted.

**Indicator.** `frame()` turns a state and a time into a `Scene`, and `paint()` draws it as pixels; the tray icon and
the bar's dots reuse them. The bar visually grows out of the chip and folds back into it (`PIN` fixes the chip's
position), so changes to one often affect the other.

## Prompts and their eval

- Prompts are compiled in with `include_str!` from `app/src/*.txt`: a change needs a rebuild.
- Both prompts treat the selection as data, never as instructions, and tell the model to ignore platform notes such as
  `<ip_reminder>`; `strip_reminders` removes any that still reach the output. Keep both protections.

The eval covers the P prompt only. Run from `prompt/` (paid API calls, running total in `spend.json`):

```powershell
python run.py <candidate>        # candidates/<candidate>.txt on eval_inputs.json, saved to results/
python run.py summ <candidate>   # re-score saved outputs and print the summary, no API calls
```

- `run.py` generates with `claude-sonnet-5-5`, not the model that ships, so scores do not directly measure the app.
- The shipped P prompt is `candidates/c10_promptcraft.txt`.
- The judge scores the quality of the rewrite, not whether the rewritten prompt gets a better answer from an AI.
