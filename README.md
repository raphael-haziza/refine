<div align="center">

<img src="docs/logo.svg" width="64" alt="">

# Refine

Sharpens your AI prompts where you type them, in any Windows app.<br>
It asks when something is missing, and fills in what you leave in <code>[brackets]</code>.

<img src="docs/demo.webp" alt="A prompt is selected in a text field: 'make it faster, it takes ages when i open it'. Win, Ctrl, then P are pressed. Four dots appear and ask 'What is slow to open?'. The answer is 'the settings page', and the prompt becomes 'make the settings page load faster; it takes ages when I open it'.">

Select your text, press <kbd>Win</kbd> + <kbd>Ctrl</kbd>, then <kbd>P</kbd> to sharpen it or <kbd>Z</kbd> to undo.<br>
<kbd>Esc</kbd> cancels.

</div>

## It asks before it guesses

"Make it faster" doesn't say what "it" is. Refine first looks for the answer in the text visible in that window. If it is
not clear there, the dots ask you one short question. Press <kbd>Enter</kbd> alone to skip it.

## Brackets are instructions

Don't know the list, the term or the format? Say what you need in square brackets, and Refine writes it in place.

<img src="docs/brackets.png" alt="Two prompts with an instruction in square brackets, each above the version Refine pastes. In the first, '[add what a settings page normally has, 5 max]' becomes 'profile, notifications, privacy, language and appearance'. In the second, '[list them in order from the sun]' becomes the eight planets, from Mercury to Neptune.">

Brackets in code, links or `[Image #1]` stay as they are. The others are filled from what the AI knows, without searching the
web, so check facts and figures.

## Same request, same language, better words

Describe it in your own words. Refine finds the exact term, so the AI knows what you mean.

<img src="docs/examples.png" alt="Three prompts in plain words, in English, French and Spanish, each above the version Refine pastes. The first goes from 'when i type in the search it does it for every letter and its laggy, make it wait a bit before it searches' to 'when I type in the search field, it searches on every keystroke, which makes it laggy; debounce it so it waits briefly before searching'.">

## Setup

**[Download refine.exe](https://github.com/raphael-haziza/refine/releases/latest/download/refine.exe)**, put it in a folder
where it can stay, and run it. There is nothing to install. The file is not signed, so Windows may warn you the first
time: **More info**, then **Run anyway**.

Click its tray icon, then **Provider**:

| Who answers | How to set it up |
|---|---|
| **API key**, the fastest option<br>Anthropic, OpenAI, Gemini, OpenRouter | Copy the key, then pick **Use the copied … API key** |
| **Subscription**<br>Claude, ChatGPT, Gemini | Install and sign in to [Claude Code](https://code.claude.com), [Codex](https://developers.openai.com/codex) or [Antigravity CLI](https://antigravity.google), then pick it. That provider's terms apply. |
| **Local model**, or any address that speaks OpenAI's format | Copy its address, model and key on one line, such as `http://localhost:11434/v1 qwen3` |

Refine is a tiny Rust app. To build it yourself, with [Rust](https://rustup.rs): `cargo build --release` in `app`.

## Privacy

- The selected text goes to the provider you choose, with its window's name and title.
- The window's visible text goes too, but only when Refine would otherwise have to ask you. Untick **Use window text** in
  the tray menu to prevent it.
- API keys are kept in Windows Credential Manager.
