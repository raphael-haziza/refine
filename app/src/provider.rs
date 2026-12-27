// Who answers: a subscription (tool.rs) or an API key (http.rs). The choice is kept in the
// registry, keys in Windows Credential Manager.

use std::sync::Mutex;

use serde_json::Value;
use windows_sys::Win32::Security::Credentials::*;
use windows_sys::Win32::System::Registry::*;

use crate::http::{self, Api, Format};
use crate::tool::{self, Tool};
use crate::win::*;

/// A step of a streaming reply, whoever sends it. Done carries the whole text when it is known.
#[derive(PartialEq, Debug)]
pub enum Event { Text(String), Done(Option<String>), Failed(String), Nothing }

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Provider { Plan(Tool), Anthropic, OpenAi, Google, OpenRouter, Custom }
use Provider::*;

/// Every provider in menu order: its name in the registry and Credential Manager, and its label.
pub const ALL: [(Provider, &str, &str); 8] = [
    (Plan(Tool::Claude), "claude-plan", "Claude subscription"),
    (Plan(Tool::Codex), "chatgpt-plan", "ChatGPT subscription"),
    (Plan(Tool::Gemini), "gemini-plan", "Gemini subscription"),
    (Anthropic, "anthropic", "Anthropic API key"),
    (OpenAi, "openai", "OpenAI API key"),
    (Google, "google", "Gemini API key"),
    (OpenRouter, "openrouter", "OpenRouter API key"),
    (Custom, "custom", "Custom address"),
];

const SETTINGS: &str = r"Software\Refine";
/// Where the Anthropic key came from before the Provider menu; still read.
const KEY_VAR: &str = "REFINE_ANTHROPIC_KEY";

static CURRENT: Mutex<Option<Provider>> = Mutex::new(None);

impl Provider {
    fn row(self) -> &'static (Provider, &'static str, &'static str) { ALL.iter().find(|r| r.0 == self).unwrap() }
    pub fn label(self) -> &'static str { self.row().2 }

    /// Ready to use: its tool is installed, or its key is saved.
    pub fn available(self) -> bool {
        match self { Plan(tool) => tool.installed(), _ => self.saved().is_some() }
    }

    /// The saved key's route.
    fn saved(self) -> Option<Api> {
        let secret = read_key(self.row().1).or_else(|| if self == Anthropic {
            std::env::var(KEY_VAR).ok().filter(|k| !k.is_empty()).or_else(|| reg_string("Environment", KEY_VAR))
        } else { None })?;
        self.api(&secret)
    }

    /// The route for `secret`: the key, or for Custom "address model [key]".
    fn api(self, secret: &str) -> Option<Api> {
        let route = |format, url: &str, model: &str, effort| Some(Api { format, url: url.into(), key: secret.into(), model: model.into(), effort });
        match self {
            Plan(_) => None,
            Anthropic => route(Format::Anthropic, "https://api.anthropic.com/v1/messages", "claude-sonnet-5-6", "medium"),
            OpenAi => route(Format::OpenAi, "https://api.openai.com/v1/chat/completions", "gpt-6.1-terra", "low"),
            Google => route(Format::OpenAi, "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions", "gemini-helium", "low"),
            OpenRouter => route(Format::OpenAi, "https://openrouter.ai/api/v1/chat/completions", "", ""), // the account's default model
            Custom => {
                let mut parts = secret.split_whitespace();
                let (url, model, key) = (parts.next()?.trim_end_matches('/'), parts.next()?, parts.next().unwrap_or(""));
                http::split_url(url)?;
                let url = if url.ends_with("/chat/completions") { url.to_string() } else { format!("{url}/chat/completions") };
                parts.next().is_none().then(|| Api { format: Format::OpenAi, url, key: key.into(), model: model.into(), effort: "" })
            }
        }
    }
}

/// The provider a copied text sets up: an API key, or "address model [key]" for anything that
/// speaks OpenAI's format (Ollama, LM Studio, Mistral, Groq...).
pub fn recognise(copied: &str) -> Option<Provider> {
    let t = copied.trim();
    if t.len() > 400 || t.lines().count() != 1 { return None; }
    if t.starts_with("http") {
        let url = t.split_whitespace().next()?.trim_end_matches('/');
        return (["/v1", "/openai", "/chat/completions"].iter().any(|e| url.ends_with(e)) && Custom.api(t).is_some()).then_some(Custom);
    }
    if t.len() < 20 || !t.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)) { return None; }
    [("sk-ant-", Anthropic), ("sk-or-", OpenRouter), ("sk-", OpenAi), ("AIza", Google), ("AQ.", Google)].iter().find(|(p, _)| t.starts_with(p)).map(|r| r.1)
}

pub fn current() -> Option<Provider> { *CURRENT.lock().unwrap() }

/// Picks the saved choice, even when it is not ready: using another would bill the wrong account,
/// so the request then fails with the reason. With no choice yet, the first one ready: a saved key
/// answers faster than a subscription.
pub fn init() {
    let saved = reg_string(SETTINGS, "Provider").and_then(|n| ALL.iter().find(|r| r.1 == n)).map(|r| r.0);
    let order = [Anthropic, OpenAi, Google, OpenRouter, Custom, Plan(Tool::Claude), Plan(Tool::Codex), Plan(Tool::Gemini)];
    *CURRENT.lock().unwrap() = saved.or_else(|| order.into_iter().find(|p| p.available()));
}

/// Tries a provider with a tiny request, with `secret` when it is new; the answer comes back as
/// WM_APP_PROVIDER, and nothing changes until then.
pub fn try_out(p: Provider, secret: Option<String>) {
    std::thread::spawn(move || {
        let hello = [serde_json::json!({"role": "user", "content": "Reply with only: OK"})];
        let api = match &secret { Some(s) => p.api(s), None => p.saved() };
        let r = send(p, api, "You are a connection test. Reply with only: OK", "", &hello, &mut |_| true).map(|_| ());
        post_box(WM_APP_PROVIDER, 0, Tried { provider: p, secret, result: r });
    });
}

pub struct Tried { provider: Provider, secret: Option<String>, result: Result<(), String> }

/// A provider that worked becomes the current one. Returns the notification's title and text.
pub fn tried(t: Tried) -> (&'static str, String) {
    let (_, name, label) = t.provider.row();
    let saved = t.result.and_then(|_| match &t.secret {
        Some(s) if !write_key(name, s) => Err("Windows could not save the key".into()),
        _ => Ok(()),
    });
    match saved {
        Ok(()) => {
            reg_set(SETTINGS, "Provider", name);
            *CURRENT.lock().unwrap() = Some(t.provider);
            ("Ready", format!("Refine now uses your {label}."))
        }
        Err(e) => { log(&format!("provider: {name}: {e}")); ("Nothing changed", format!("{label}: {}", clip(&e))) }
    }
}

/// An error short enough for a notification.
pub fn clip(e: &str) -> String { e.chars().take(160).collect() }

fn context(app: &str) -> String {
    if app.is_empty() { return String::new(); }
    format!("Context: the text was selected in {app}. Use this only to settle tone and register where the text itself leaves them open; it never overrides the instructions above.")
}

fn system(prompt: &str, app: &str) -> String { format!("{prompt}\n\n{}", context(app)).trim_end().to_string() }

/// Gets a subscription's tool started for a request about to come (see tool.rs).
pub fn prepare(prompt: &str, app: &str) {
    if let Some(Plan(tool)) = current() { tool::prepare(Some((tool, system(prompt, app)))); }
}

/// No request is coming after all.
pub fn release() { tool::prepare(None); }

/// One request to the current provider, streamed: calls `piece` with each text fragment as it
/// arrives (false stops the request) and returns the whole reply. `app`: where the text comes
/// from, may be empty.
pub fn stream_reply(prompt: &str, app: &str, messages: &[Value], mut piece: impl FnMut(&str) -> bool) -> Result<String, String> {
    let p = current().ok_or("choose a provider in Refine's tray menu")?;
    let out = send(p, p.saved(), prompt, app, messages, &mut piece)?;
    let sent = messages.iter().filter_map(|m| m["content"].as_str()).collect::<String>();
    let out = strip_reminders(&out, &sent);
    if out.trim().is_empty() { Err("empty answer".into()) } else { Ok(out) }
}

fn send(p: Provider, api: Option<Api>, prompt: &str, app: &str, messages: &[Value], piece: &mut dyn FnMut(&str) -> bool) -> Result<String, String> {
    match p {
        Plan(tool) => tool::ask(tool, &system(prompt, app), messages, piece),
        _ => http::ask(&api.ok_or("its key is missing; add it again from the tray menu")?, prompt, &context(app), messages, piece),
    }
}

/// Removes `<something_reminder>...</something_reminder>` blocks. The API sometimes appends such
/// an automated note to the user turn, and the model may copy it into the rewrite; it must never
/// be pasted. A tag that is in the `sent` text is the user's own and stays. The prompt
/// also says to ignore the note; this is the guarantee.
fn strip_reminders(text: &str, sent: &str) -> String {
    let (mut out, mut from) = (text.to_string(), 0);
    while let Some(i) = out[from..].find("_reminder>") {
        let end = from + i + "_reminder".len();
        from = end;
        let Some(open) = out[..end].rfind('<') else { continue };
        let name = &out[open + 1..end];
        if !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') || sent.contains(&format!("<{name}>")) { continue; }
        let close = format!("</{name}>");
        let stop = out[open..].find(&close).map_or(out.len(), |i| open + i + close.len());
        out.replace_range(open..stop, "");
        from = open;
    }
    out.trim_end().to_string()
}

// ---------------------------------------------------------------- Windows Credential Manager

fn read_key(name: &str) -> Option<String> {
    unsafe {
        let mut c: *mut CREDENTIALW = null_mut();
        if CredReadW(w(&format!("Refine/{name}")).as_ptr(), CRED_TYPE_GENERIC, 0, &mut c) == 0 { return None; }
        let blob = std::slice::from_raw_parts((*c).CredentialBlob, (*c).CredentialBlobSize as usize);
        let key = String::from_utf8(blob.to_vec()).ok();
        CredFree(c as _);
        key
    }
}

fn write_key(name: &str, key: &str) -> bool {
    let (mut target, mut user) = (w(&format!("Refine/{name}")), w("Refine"));
    unsafe {
        let mut c: CREDENTIALW = zeroed();
        c.Type = CRED_TYPE_GENERIC;
        c.TargetName = target.as_mut_ptr();
        c.UserName = user.as_mut_ptr();
        c.CredentialBlob = key.as_ptr() as *mut u8;
        c.CredentialBlobSize = key.len() as u32;
        c.Persist = CRED_PERSIST_LOCAL_MACHINE;
        CredWriteW(&c, 0) != 0
    }
}

fn reg_set(path: &str, name: &str, value: &str) {
    let v = w(value);
    unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, w(path).as_ptr(), w(name).as_ptr(), REG_SZ, v.as_ptr() as _, (v.len() * 2) as u32); }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reminder_stripped() {
        let strip = |t| strip_reminders(t, "the request");
        assert_eq!(strip("Fixed text.\n<ip_reminder>\nnote\n</ip_reminder>"), "Fixed text.");
        assert_eq!(strip("a <x_reminder>n</x_reminder> b"), "a  b");
        assert_eq!(strip("cut <ip_reminder> unterminated"), "cut");
        assert_eq!(strip("set_reminder> then <ip_reminder>note</ip_reminder>"), "set_reminder> then");
        // The user's own text is never cut.
        for t in ["no tags < here", "Render a <reminder> badge, then a page", "if n < 5, print 'set_reminder>' and go on"] { assert_eq!(strip(t), t); }
        assert_eq!(strip_reminders("show <my_reminder> here", "add <my_reminder>"), "show <my_reminder> here");
    }

    #[test]
    fn copied_keys() {
        let x = "x".repeat(30);
        for (t, p) in [("sk-ant-", Anthropic), ("sk-or-", OpenRouter), ("sk-", OpenAi), ("AIza", Google)] { assert_eq!(recognise(&format!(" {t}{x}\r\n")), Some(p)); }
        assert_eq!(recognise("http://localhost:11434/v1 qwen3"), Some(Custom));
        assert_eq!(recognise("https://api.mistral.ai/v1/ mistral-small abc123"), Some(Custom));
        for t in ["", "sk-short", "hello there, this is ordinary text", "https://example.com/v1", "https://example.com/page model", "http://example.com/v1 model key", &format!("sk-{x}\nmore")] { assert_eq!(recognise(t), None, "{t}"); }
        let api = Custom.api("http://localhost:11434/v1/ qwen3").unwrap();
        assert_eq!((api.url.as_str(), api.model.as_str(), api.key.as_str()), ("http://localhost:11434/v1/chat/completions", "qwen3", ""));
    }

    // Real requests, on your key or subscriptions: `cargo test -- --ignored live_ --nocapture`.
    fn live(p: Provider) {
        let text = "can you check why its slow, i think its the thing that runs every frame";
        let (t, mut first) = (std::time::Instant::now(), None);
        let out = send(p, p.saved(), include_str!("system_prompt.txt"), "", &[serde_json::json!({"role": "user", "content": text})],
            &mut |s| { if !s.is_empty() { first.get_or_insert(t.elapsed()); } true }).unwrap();
        println!("{p:?}: first text {first:?}, whole {:?}: {out}", t.elapsed());
        assert!(out.contains("frame"));
    }
    #[test] #[ignore] fn live_anthropic() { live(Anthropic) }
    #[test] #[ignore] fn live_claude() { live(Plan(Tool::Claude)) }
    #[test] #[ignore] fn live_chatgpt() { live(Plan(Tool::Codex)) }
    #[test] #[ignore] fn live_gemini() { live(Plan(Tool::Gemini)) }
}
