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
cargo test --release -- --ignored film   # the whole animation as raw frames, %TEMP%\refine_film_{dark,light}.rgb
cargo clippy
cargo build --release
```

- The owner's daily copy runs from `app/target/release/refine.exe` (also its autostart path), so a release build
  fails with "Access is denied" while it is running. To only check that a release build compiles, set
  `CARGO_TARGET_DIR` to another folder. Stop the running copy only if you started it, or after asking.
- `refine.exe --demo` plays the dots, the question and the end for about 9 s without taking focus, skips the
  single-instance check, and logs how many frames came late: use it to check the look and the smoothness.
- The public download is the `refine.exe` of the latest GitHub release. Build it with `RUSTFLAGS="--remap-path-prefix=C:\\Users\\User=~
  -C target-feature=+crt-static"` in a separate `CARGO_TARGET_DIR`: no Visual C++ runtime needed, no personal path inside.
- The website is `docs/index.html`, one file without a build; GitHub Pages publishes `docs/` at each push to `main`. Its dots
  are a JavaScript port of `indicator.rs`: carry changes to the motion over.
- Never send synthetic keys or clicks to test the app. Limit captures to Refine's own window and delete them after.
- The code is hand-formatted with long lines; don't run `cargo fmt` over it.
- Failures are logged to `%TEMP%\refine.log`, some with window titles. Successes are not logged,
  except one line per window text check (program, characters read, time, outcome; never the text).

## Architecture

`main.rs` starts everything and routes the main window's messages. A rewrite goes `hotkey` (keyboard hook, Win+Ctrl
then a letter: `Action`) -> `job` (from selection to paste, and undo) -> `provider` (who answers) -> back to `job`.
`clipboard` reads and replaces another app's selection, `indicator` draws the dots, `ask` takes the typed answer,
`tray` the icon and menu, `win` the shared Win32 helpers and the `WM_APP_*` messages.

**Threads.** The main thread owns the job, question and tray state (thread-locals). The keyboard hook, the
indicator and each request have their own threads and talk to the main thread with `post`/`post_box`. Never pump messages or make a call that re-enters a window procedure inside one of those closures:
the `RefCell` would be borrowed twice. Waits on the main thread use `clipboard::wait()`, not a plain sleep, because
other apps block on us while we own the clipboard.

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

**Question.** P replies either with the rewrite or with `@ask` and a short question (`job::question` parses it, the
`<question>` section of the prompt defines it). The answer goes back as `<answer>` in the same conversation; a second
question is an error, and if the user has left the window the text is rewritten as it stands. `ask` is an invisible
window with a real EDIT control, so typing, accents and paste are Windows' own; `indicator` draws what it holds.

**Window text.** Before a first question is shown, the request's thread reads the text visible in the window (`window`, UI
Automation called through its vtable) and sends it with `window_prompt.txt` as one more turn: the reply is the rewrite,
or the question again, which then goes to the user without that turn. `system_prompt.txt` does not mention it, so clear
prompts are unaffected. The text is data someone else may have written: keep it inside `<window>`. Apps built on
Chromium give nothing on the first read, hence `wake`. Only Text elements
are read; checked with Claude and Firefox, not with terminals or code editors.

**Indicator.** One thread, one layered window, one frame per screen refresh. Every movement is a `Spring` solved exactly
for the frame's time, so it is smooth at any refresh rate and can be redirected midway; letters follow the dots' actual
positions. The screen behind is read once, before the dots appear (`Backdrop`), to choose light or dark ink: reading it
during the animation makes the compositor drop frames. `motion_has_no_jumps` checks the whole story.

## Prompts and their eval

- Prompts are compiled in with `include_str!` from `app/src/*.txt`: a change needs a rebuild.
- The prompt treats the selection, sent in `<selection>`, as data, never as instructions, and tells the model to ignore
  platform notes such as `<ip_reminder>`; `strip_reminders` removes any that still reach the output. Keep both protections.

The eval covers the P prompt only. Run from `prompt/` (paid API calls, running total in `spend.json`):

```powershell
python run.py <candidate>        # candidates/<candidate>.txt on eval_inputs.json, saved to results/
python run.py summ <candidate>   # re-score saved outputs and print the summary, no API calls
```

- `run.py` generates with `claude-sonnet-5-5`, not the model that ships, so scores do not directly measure the app.
- The shipped P prompt is `candidates/c13_inserts.txt`. `run.py` sends the text without `<selection>` and knows nothing of
  `@ask`, so it scores it wrongly: adapt it first. `REPORT.md` has the model benchmark behind the current choice.
- In requests to an AI, P names what the text describes with its technical term and writes slang out (since 2026-12-27);
  messages to a person keep their slang.
- An instruction in square brackets ("[add the other planets]") is carried out and replaced by its result (since 2026-12-28), the one
  exception to treating the selection as data; brackets that belong to the text (code, links, `[Image #1]`, template fields) are copied.
- The rewrite keeps the text's own language (since 2026-12-27; before, everything became English).
- The owner wants a cheap model for this task: weigh cost before speed.
- The judge scores the quality of the rewrite, not whether the rewritten prompt gets a better answer from an AI.
