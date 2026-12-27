# Refine

A tiny Windows tray app that sharpens your AI prompts where you type them. Select your text in any app, press
**Win+Ctrl** then **P**, and a clearer version replaces it.

| After Win+Ctrl | |
|---|---|
| **P** | Rewrite the selection as a precise English prompt |
| **C** | Open a small bar: ask about the selection, or say how to change it (Ctrl+Enter always asks) |
| **Z** | Undo the last rewrite |
| **Esc** | Cancel |

It is a single exe of about 0.5 MB, written in Rust directly on Win32.

## Who answers

Click the tray icon, then **Provider**:

- **A subscription you already have.** Claude, ChatGPT or Gemini, through the provider's own app
  ([Claude Code](https://code.claude.com), [Codex](https://developers.openai.com/codex),
  [Antigravity CLI](https://antigravity.google)), installed and signed in. Refine never sees your login. Your use
  stays subject to that provider's terms.
- **An API key.** Copy it, open the menu, click "Use the copied ... API key". Anthropic, OpenAI, Gemini and OpenRouter
  keys are recognised.
- **Anything that speaks OpenAI's format**, including local models. Copy one line with the address, the model and, if
  needed, the key, such as `http://localhost:11434/v1 qwen3`, then use the same menu.

A choice is tested with a tiny request before it is used. API keys are kept in Windows Credential Manager. An API key
is usually faster than a subscription.

The text you select, and the name and title of the window it comes from, are sent to the provider you choose.

## Build

With [Rust](https://rustup.rs) installed:

```powershell
cd app
cargo build --release
```

The app is then `app/target/release/refine.exe`. Turn on **Start with Windows** from its tray menu.
