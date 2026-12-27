# Refine

Sharpens your AI prompts where you type them, in any Windows app. One small exe, written in Rust.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/demo-dark.gif">
  <img alt="A selected prompt, 'make it faster, it takes ages when i open it'. Four dots appear and ask 'What is slow to open?'. After the answer, 'the settings page', the prompt is replaced by a precise one." src="docs/demo-light.gif">
</picture>

Select your text, press **Win+Ctrl**, then:

| | |
|---|---|
| **P** | Rewrite it as a precise prompt, in the same language |
| **Z** | Undo |
| **Esc** | Cancel |

When your text never says what to act on, Refine looks for the answer in the text visible in that window. If it is not
clear there, it asks you a short question; press Enter alone to skip it.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/examples-dark.png">
  <img alt="Two rough prompts, one in French, next to the precise versions Refine pastes, each in its own language." src="docs/examples-light.png">
</picture>

## Setup

With [Rust](https://rustup.rs) installed:

```powershell
cd app
cargo build --release
```

Run `app/target/release/refine.exe`, then click its tray icon and choose a **Provider**:

- **An API key** (Anthropic, OpenAI, Gemini or OpenRouter), the fastest option: copy it, then pick "Use the copied ...
  API key". It is kept in Windows Credential Manager.
- **A Claude, ChatGPT or Gemini subscription**, through [Claude Code](https://code.claude.com),
  [Codex](https://developers.openai.com/codex) or [Antigravity CLI](https://antigravity.google), installed and signed in.
  That provider's terms apply.
- **A local model**, or anything else that speaks OpenAI's format: copy its address, model and key on one line, such as
  `http://localhost:11434/v1 qwen3`.

The selected text, with its window's name and title, is sent to the provider you choose. The window's visible text is
sent too, but only when Refine would otherwise have to ask; untick **Use window text** in the tray menu to prevent it.
