// API keys: one streamed request, through WinHTTP, Windows' own HTTPS client (system TLS,
// certificates and proxy settings), so the app ships no network stack.

use serde_json::{json, Value};
use windows_sys::Win32::Networking::WinHttp::*;

use crate::provider::Event;
use crate::win::*;

/// The two request formats: Anthropic's Messages, and the chat completions most others take.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Format { Anthropic, OpenAi }

/// Where a request goes. An empty `model` or `effort` is left out of the request.
#[derive(Clone, PartialEq, Debug)]
pub struct Api { pub format: Format, pub url: String, pub key: String, pub model: String, pub effort: &'static str }

/// `context` follows `prompt` in the system text, apart from it so the prompt stays cached.
fn body(api: &Api, prompt: &str, context: &str, messages: &[Value]) -> Value {
    let mut body = match api.format {
        Format::Anthropic => {
            let size = serde_json::to_string(messages).map_or(0, |s| s.len());
            let mut system = vec![json!({"type": "text", "text": prompt, "cache_control": {"type": "ephemeral"}})];
            if !context.is_empty() { system.push(json!({"type": "text", "text": context})); }
            // Fast mode at low effort: faster than a smaller model with thinking off, and it scored
            // as well on the prompt eval. Its brief thinking counts toward max_tokens.
            json!({
                "max_tokens": (size + 4096).min(32_000), "speed": "fast",
                "output_config": {"effort": api.effort}, "system": system, "messages": messages,
            })
        }
        Format::OpenAi => {
            let mut all = vec![json!({"role": "system", "content": format!("{prompt}\n\n{context}").trim_end()})];
            all.extend_from_slice(messages);
            let mut b = json!({"messages": all});
            if !api.effort.is_empty() { b["reasoning_effort"] = api.effort.into(); }
            b
        }
    };
    body["stream"] = true.into();
    if !api.model.is_empty() { body["model"] = api.model.as_str().into(); }
    body
}

/// What one server-sent event means.
fn read(format: Format, v: &Value) -> Event {
    if let Some(e) = v.get("error").filter(|e| !e.is_null()) {
        return Event::Failed(e["message"].as_str().unwrap_or("the stream failed").to_string());
    }
    let (text, stop) = match format {
        Format::Anthropic => (&v["delta"]["text"], &v["delta"]["stop_reason"]),
        Format::OpenAi => (&v["choices"][0]["delta"]["content"], &v["choices"][0]["finish_reason"]),
    };
    match (text.as_str(), stop.as_str()) {
        (Some(t), _) if !t.is_empty() => Event::Text(t.to_string()),
        (_, Some("end_turn" | "stop")) => Event::Done(None),
        (_, Some(reason)) => Event::Failed(format!("stopped early: {reason}")),
        _ => Event::Nothing,
    }
}

/// (https, host, port, path) of a web address. Plain http is only for this PC: a key must not
/// travel unencrypted.
pub fn split_url(url: &str) -> Option<(bool, String, u16, String)> {
    let (secure, rest) = match url.strip_prefix("https://") { Some(r) => (true, r), None => (false, url.strip_prefix("http://")?) };
    let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let (host, port) = match host.split_once(':') { Some((h, p)) => (h, p.parse().ok()?), None => (host, if secure { 443 } else { 80 }) };
    let local = matches!(host, "localhost" | "127.0.0.1");
    (!host.is_empty() && !host.contains('@') && (secure || local)).then(|| (secure, host.to_string(), port, path.to_string()))
}

/// Sends the conversation; calls `piece` with each text fragment as it arrives (false stops the
/// request) and returns the whole reply.
pub fn ask(api: &Api, prompt: &str, context: &str, messages: &[Value], piece: &mut dyn FnMut(&str) -> bool) -> Result<String, String> {
    struct Handle(*mut std::ffi::c_void);
    impl Drop for Handle { fn drop(&mut self) { unsafe { WinHttpCloseHandle(self.0); } } }
    let fail = |what: &str| format!("{what} failed (error {})", unsafe { GetLastError() });
    let (secure, host, port, path) = split_url(&api.url).ok_or("the address is not valid")?;
    let body = body(api, prompt, context, messages).to_string();
    let auth = match api.format {
        Format::Anthropic => format!("anthropic-version: 2026-10-21\r\nx-api-key: {}", api.key),
        Format::OpenAi if api.key.is_empty() => String::new(),
        Format::OpenAi => format!("authorization: Bearer {}", api.key),
    };
    let headers = w(format!("content-type: application/json\r\n{auth}").trim_end());
    let mut raw = Vec::new(); // the whole response
    let mut status = 0u32;
    unsafe {
        let session = Handle(WinHttpOpen(w("Refine").as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, null(), null(), 0));
        if session.0.is_null() { return Err(fail("WinHttpOpen")); }
        WinHttpSetTimeouts(session.0, 10_000, 10_000, 30_000, 90_000);
        let connection = Handle(WinHttpConnect(session.0, w(&host).as_ptr(), port, 0));
        if connection.0.is_null() { return Err(fail("connect")); }
        let request = Handle(WinHttpOpenRequest(connection.0, w("POST").as_ptr(), w(&path).as_ptr(), null(), null(), null(), if secure { WINHTTP_FLAG_SECURE } else { 0 }));
        if request.0.is_null()
            || WinHttpSendRequest(request.0, headers.as_ptr(), u32::MAX, body.as_ptr() as _, body.len() as u32, body.len() as u32, 0) == 0
            || WinHttpReceiveResponse(request.0, null_mut()) == 0 { return Err(fail("request")); }
        let mut len = 4u32;
        WinHttpQueryHeaders(request.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, null(), &mut status as *mut u32 as _, &mut len, null_mut());

        // Server-sent events, one `data:` line each; text goes out as soon as its line ends.
        let (mut out, mut done, mut seen, mut buf) = (String::new(), false, 0, [0u8; 4096]);
        loop {
            let mut n = 0u32;
            if WinHttpReadData(request.0, buf.as_mut_ptr() as _, buf.len() as u32, &mut n) == 0 { return Err(fail("read")); }
            if n == 0 { break; }
            raw.extend_from_slice(&buf[..n as usize]);
            if status != 200 { continue; }
            while let Some(end) = raw[seen..].iter().position(|&b| b == b'\n') {
                let line = String::from_utf8_lossy(&raw[seen..seen + end]).into_owned();
                seen += end + 1;
                let Some(data) = line.trim_end().strip_prefix("data:").map(str::trim_start) else { continue };
                if data == "[DONE]" { continue; }
                match read(api.format, &serde_json::from_str(data).map_err(|e| e.to_string())?) {
                    Event::Text(t) => { out.push_str(&t); if !piece(&t) { return Err("cancelled".into()); } }
                    Event::Done(_) => done = true,
                    Event::Failed(e) => return Err(e),
                    Event::Nothing => {}
                }
            }
        }
        if status == 200 { return if done { Ok(out) } else { Err("the reply was cut off".into()) }; }
    }
    if matches!(status, 401 | 403) { return Err("the API key was refused".into()); }
    // Google wraps its error object in a list.
    let v: Value = serde_json::from_slice(&raw).unwrap_or_default();
    let message = v["error"]["message"].as_str().or(v[0]["error"]["message"].as_str());
    Err(format!("HTTP {status}: {}", message.map_or_else(|| String::from_utf8_lossy(&raw).into_owned(), str::to_string)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events() {
        let a = |s: &str| read(Format::Anthropic, &serde_json::from_str(s).unwrap());
        assert_eq!(a(r#"{"type":"content_block_delta","delta":{"type":"text_delta","text":"hi"}}"#), Event::Text("hi".into()));
        assert_eq!(a(r#"{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"x"}}"#), Event::Nothing);
        assert_eq!(a(r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"}}"#), Event::Done(None));
        assert!(matches!(a(r#"{"type":"message_delta","delta":{"stop_reason":"max_tokens"}}"#), Event::Failed(_)));
        assert_eq!(a(r#"{"type":"error","error":{"message":"busy"}}"#), Event::Failed("busy".into()));
        let o = |s: &str| read(Format::OpenAi, &serde_json::from_str(s).unwrap());
        assert_eq!(o(r#"{"choices":[{"delta":{"content":"hi"},"finish_reason":null}]}"#), Event::Text("hi".into()));
        assert_eq!(o(r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#), Event::Done(None));
        assert_eq!(o(r#"{"choices":[],"usage":{}}"#), Event::Nothing);
    }

    #[test]
    fn urls() {
        assert_eq!(split_url("https://api.openai.com/v1/x"), Some((true, "api.openai.com".into(), 443, "/v1/x".into())));
        assert_eq!(split_url("http://localhost:11434/v1"), Some((false, "localhost".into(), 11434, "/v1".into())));
        for bad in ["http://example.com/v1", "https:///v1", "ftp://x/y", "https://a@b/v1"] { assert_eq!(split_url(bad), None, "{bad}"); }
    }

    #[test]
    fn request_bodies() {
        let api = |format| Api { format, url: String::new(), key: String::new(), model: "m".into(), effort: "low" };
        let msgs = [json!({"role": "user", "content": "hi"})];
        let a = body(&api(Format::Anthropic), "P", "C", &msgs);
        assert_eq!((a["system"][0]["text"].as_str(), a["system"][1]["text"].as_str(), a["model"].as_str()), (Some("P"), Some("C"), Some("m")));
        let o = body(&api(Format::OpenAi), "P", "C", &msgs);
        assert_eq!((o["messages"][0]["content"].as_str(), o["messages"][1]["content"].as_str()), (Some("P\n\nC"), Some("hi")));
        assert_eq!((o["reasoning_effort"].as_str(), o["stream"].as_bool()), (Some("low"), Some(true)));
    }
}
