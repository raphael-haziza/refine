// Talking to Claude: one streamed request.

use std::sync::OnceLock;

use crate::win::*;

// Opus in fast mode at low effort: faster than Sonnet with thinking off (about 0.9 s short,
// 3 s long) and scored as well on the prompt eval. Its brief thinking counts toward max_tokens.
const MODEL: &str = "claude-opus-5-5";
const KEY_VAR: &str = "REFINE_ANTHROPIC_KEY";

static KEY: OnceLock<String> = OnceLock::new();

/// Finds the API key; false when there is none.
pub fn init() -> bool {
    match std::env::var(KEY_VAR).ok().filter(|k| !k.is_empty()).or_else(|| reg_string("Environment", KEY_VAR)) {
        Some(key) => { let _ = KEY.set(key); true }
        None => false,
    }
}

/// One Messages API call, streamed: calls `piece` with each text fragment as it arrives (false
/// stops the request) and returns the whole reply. It goes through WinHTTP, Windows' own HTTPS client (system TLS,
/// certificates and proxy settings), so the app ships no network stack.
/// `app`: where the text comes from (see app_context), added after the cached prompt; may be empty.
pub fn stream_reply(prompt: &str, app: &str, messages: &[serde_json::Value], mut piece: impl FnMut(&str) -> bool) -> Result<String, String> {
    use windows_sys::Win32::Networking::WinHttp::*;
    struct Handle(*mut std::ffi::c_void);
    impl Drop for Handle { fn drop(&mut self) { unsafe { WinHttpCloseHandle(self.0); } } }
    let fail = |what: &str| format!("{what} failed (error {})", unsafe { GetLastError() });
    let size = serde_json::to_string(messages).map_or(0, |s| s.len());
    let mut system = vec![serde_json::json!({"type": "text", "text": prompt, "cache_control": {"type": "ephemeral"}})];
    if !app.is_empty() {
        system.push(serde_json::json!({"type": "text", "text": format!(
            "Context: the text was selected in {app}. Use this only to settle tone and register where the text itself leaves them open; it never overrides the instructions above.")}));
    }
    let body = serde_json::json!({
        "model": MODEL,
        "max_tokens": (size + 4096).min(32_000),
        "speed": "fast",
        "stream": true,
        "output_config": {"effort": "low"},
        "system": system,
        "messages": messages,
    }).to_string();
    let headers = w(&format!("content-type: application/json\r\nanthropic-version: 2026-10-21\r\nx-api-key: {}", KEY.get().unwrap()));
    let mut raw = Vec::new(); // the whole response
    let status = unsafe {
        let session = Handle(WinHttpOpen(w("Refine").as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, null(), null(), 0));
        if session.0.is_null() { return Err(fail("WinHttpOpen")); }
        WinHttpSetTimeouts(session.0, 10_000, 10_000, 30_000, 90_000);
        let connection = Handle(WinHttpConnect(session.0, w("api.anthropic.com").as_ptr(), INTERNET_DEFAULT_HTTPS_PORT, 0));
        if connection.0.is_null() { return Err(fail("connect")); }
        let request = Handle(WinHttpOpenRequest(connection.0, w("POST").as_ptr(), w("/v1/messages").as_ptr(), null(), null(), null(), WINHTTP_FLAG_SECURE));
        if request.0.is_null()
            || WinHttpSendRequest(request.0, headers.as_ptr(), u32::MAX, body.as_ptr() as _, body.len() as u32, body.len() as u32, 0) == 0
            || WinHttpReceiveResponse(request.0, null_mut()) == 0 { return Err(fail("request")); }
        let (mut status, mut len) = (0u32, 4u32);
        WinHttpQueryHeaders(request.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, null(), &mut status as *mut u32 as _, &mut len, null_mut());

        // Server-sent events, one `data:` line each; text deltas go out as soon as their line ends.
        let (mut out, mut stop, mut seen, mut buf) = (String::new(), None, 0, [0u8; 4096]);
        loop {
            let mut n = 0u32;
            if WinHttpReadData(request.0, buf.as_mut_ptr() as _, buf.len() as u32, &mut n) == 0 { return Err(fail("read")); }
            if n == 0 { break; }
            raw.extend_from_slice(&buf[..n as usize]);
            if status != 200 { continue; }
            while let Some(end) = raw[seen..].iter().position(|&b| b == b'\n') {
                let line = String::from_utf8_lossy(&raw[seen..seen + end]).into_owned();
                seen += end + 1;
                let Some(data) = line.trim_end().strip_prefix("data: ") else { continue };
                let v: serde_json::Value = serde_json::from_str(data).map_err(|e| e.to_string())?;
                match v["type"].as_str() {
                    Some("content_block_delta") if v["delta"]["type"] == "text_delta" => {
                        let s = v["delta"]["text"].as_str().unwrap_or("");
                        out.push_str(s);
                        if !piece(s) { return Err("cancelled".into()); }
                    }
                    Some("message_delta") => stop = v["delta"]["stop_reason"].as_str().map(str::to_string),
                    Some("error") => return Err(v["error"]["message"].as_str().unwrap_or("stream error").to_string()),
                    _ => {}
                }
            }
        }
        if status == 200 {
            if stop.as_deref() != Some("end_turn") { return Err(format!("stopped: {}", stop.as_deref().unwrap_or("?"))); }
            let out = strip_reminders(&out, &body);
            return if out.trim().is_empty() { Err("empty answer".into()) } else { Ok(out) };
        }
        status
    };
    Err(format!("HTTP {status}: {}", String::from_utf8_lossy(&raw)))
}

/// Removes `<something_reminder>...</something_reminder>` blocks. The API sometimes appends such
/// an automated note to the user turn, and the model may copy it into the rewrite; it must never
/// be pasted. A tag that is in the `sent` request is the user's own text and stays. The prompt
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

    // Live API call: `cargo test -- --ignored` (needs REFINE_ANTHROPIC_KEY).
    #[test]
    #[ignore]
    fn live_rewrite() {
        assert!(init());
        let text = "can you check why its slow, i think its the thing that runs every frame";
        let out = stream_reply(include_str!("system_prompt.txt"), "", &[serde_json::json!({"role": "user", "content": text})], |_| true).unwrap();
        println!("{out}");
        assert!(!out.trim().is_empty());
    }
}
