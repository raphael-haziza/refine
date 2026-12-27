// Subscriptions: the provider's own command-line tool, installed and signed in by the user, runs
// the request. Refine never sees the login. Starting a tool takes a second or so, so it is started
// as soon as Win+Ctrl is pressed (prepare) and waits for its question; unused, it is stopped.

use std::io::{BufRead, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use crate::provider::Event;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Tool { Claude, Codex, Gemini }

const TIMEOUT: Duration = Duration::from_secs(90);

impl Tool {
    /// The tool's program, on PATH or where its installer puts it.
    // ponytail: .exe only; npm installs are .cmd scripts, which can't take a multi-line prompt.
    fn path(self) -> Option<PathBuf> {
        let (exe, var, usual) = match self {
            Tool::Claude => ("claude.exe", "USERPROFILE", r".local\bin"),
            Tool::Codex => ("codex.exe", "LOCALAPPDATA", r"Programs\OpenAI\Codex\bin"),
            Tool::Gemini => ("agy.exe", "LOCALAPPDATA", r"agy\bin"),
        };
        let usual = std::env::var_os(var).map(|d| PathBuf::from(d).join(usual));
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).chain(usual).map(|d| d.join(exe)).find(|p| p.is_file())
    }

    pub fn installed(self) -> bool { self.path().is_some() }

    fn args(self, system: &str) -> Vec<&str> {
        match self {
            // No tools, settings, plugins or saved session: only the prompt and the text.
            Tool::Claude => vec!["-p", "--model", "claude-opus-5-5", "--effort", "low", "--system-prompt", system, "--tools", "",
                "--setting-sources", "", "--strict-mcp-config", "--disable-slash-commands", "--no-session-persistence",
                "--input-format", "stream-json", "--output-format", "stream-json", "--include-partial-messages", "--verbose"],
            Tool::Codex => vec!["app-server"],
            Tool::Gemini => vec!["-p", "", "--mode", "plan", "--model", "gemini-helium-low", "--input-format", "stream-json", "--output-format", "stream-json"],
        }
    }

    /// The question, as the line the tool reads. Codex also needs its `thread`.
    fn question(self, system: &str, text: &str, thread: &str) -> Value {
        match self {
            Tool::Claude => json!({"type": "user", "message": {"role": "user", "content": text}}),
            Tool::Codex => json!({"id": 3, "method": "turn/start", "params": {"threadId": thread, "input": [{"type": "text", "text": text}], "effort": "low"}}),
            // It has no option for a system prompt.
            Tool::Gemini => json!({"event": "user", "message": {"role": "user", "content": format!("{system}\n\nThe user message follows.\n\n{text}")}}),
        }
    }

    /// What one line of the tool's output means.
    fn read(self, v: &Value) -> Event {
        let text = |t: &Value| t.as_str().filter(|t| !t.is_empty()).map_or(Event::Nothing, |t| Event::Text(t.to_string()));
        let failed = |e: &Value| Event::Failed(e.as_str().unwrap_or("the request failed").to_string());
        let done = |t: &Value| Event::Done(t.as_str().map(str::to_string));
        match self {
            Tool::Claude => match v["type"].as_str() {
                Some("stream_event") if v["event"]["delta"]["type"] == "text_delta" => text(&v["event"]["delta"]["text"]),
                Some("result") if v["is_error"] == false => done(&v["result"]),
                Some("result") => failed(&v["result"]),
                _ => Event::Nothing,
            },
            Tool::Codex => match v["method"].as_str() {
                Some("item/agentMessage/delta") => text(&v["params"]["delta"]),
                Some("turn/completed") if v["params"]["turn"]["status"] == "completed" => Event::Done(None),
                Some("turn/completed") => failed(&v["params"]["turn"]["error"]["message"]),
                None if v["error"].is_object() => failed(&v["error"]["message"]),
                _ => Event::Nothing,
            },
            Tool::Gemini => match v["event"].as_str() {
                Some("step_update") if v["step_update"]["step_type"] == "agent_response" => text(&v["step_update"]["text_delta"]),
                Some("result") if v["result"]["status"] == "SUCCESS" => done(&v["result"]["response"]),
                Some("result") => failed(&v["result"]["error"]),
                _ => Event::Nothing,
            },
        }
    }
}

/// A started tool, waiting for its question.
struct Session { tool: Tool, system: String, child: Child, stdin: ChildStdin, lines: Receiver<Value> }

impl Drop for Session {
    fn drop(&mut self) { let _ = self.child.kill(); let _ = self.child.wait(); }
}

impl Session {
    fn start(tool: Tool, system: &str) -> Result<Session, String> {
        let path = tool.path().ok_or("its app is not installed")?;
        // An empty folder of its own, so the tool picks up no project files or instructions.
        let dir = std::env::temp_dir().join("refine-work");
        let _ = std::fs::create_dir_all(&dir);
        let mut child = Command::new(path).args(tool.args(system)).current_dir(&dir)
            // With a key in the environment these would bill it instead of the subscription.
            .env_remove("ANTHROPIC_API_KEY").env_remove("ANTHROPIC_AUTH_TOKEN").env_remove("OPENAI_API_KEY").env_remove("GEMINI_API_KEY")
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW).spawn().map_err(|e| e.to_string())?;
        let (stdin, stdout) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
        let (tx, lines) = channel();
        std::thread::spawn(move || for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Ok(v) = serde_json::from_str(&line) { if tx.send(v).is_err() { break; } }
        });
        let mut s = Session { tool, system: system.to_string(), child, stdin, lines };
        if tool == Tool::Codex {
            s.send(&json!({"id": 1, "method": "initialize", "params": {"clientInfo": {"name": "refine", "title": "Refine", "version": env!("CARGO_PKG_VERSION")}}}))?;
            s.send(&json!({"method": "initialized"}))?;
            s.send(&json!({"id": 2, "method": "thread/start", "params": {"cwd": dir, "ephemeral": true, "sandbox": "read-only", "approvalPolicy": "never", "baseInstructions": system}}))?;
        }
        Ok(s)
    }

    fn send(&mut self, v: &Value) -> Result<(), String> {
        writeln!(self.stdin, "{v}").and_then(|_| self.stdin.flush()).map_err(|_| "its app stopped; open it once and check you are signed in".to_string())
    }

    fn ask(mut self, text: &str, piece: &mut dyn FnMut(&str) -> bool) -> Result<String, String> {
        let (t, mut out) = (Instant::now(), String::new());
        if self.tool != Tool::Codex { let q = self.tool.question(&self.system, text, ""); self.send(&q)?; }
        loop {
            // Wakes up regularly, so Esc works before the first word too.
            let v = match self.lines.recv_timeout(Duration::from_millis(100)) {
                Ok(v) => v,
                Err(RecvTimeoutError::Timeout) if t.elapsed() > TIMEOUT => return Err("no answer in time".into()),
                Err(RecvTimeoutError::Timeout) => { if !piece("") { return Err("cancelled".into()); } continue }
                Err(RecvTimeoutError::Disconnected) => return Err("its app stopped; open it once and check you are signed in".into()),
            };
            if let Some(thread) = v["result"]["thread"]["id"].as_str().filter(|_| self.tool == Tool::Codex) {
                let q = self.tool.question("", text, thread);
                self.send(&q)?;
                continue;
            }
            match self.tool.read(&v) {
                Event::Text(t) => { out.push_str(&t); if !piece(&t) { return Err("cancelled".into()); } }
                Event::Done(whole) => return Ok(whole.unwrap_or(out)),
                Event::Failed(e) => return Err(e),
                Event::Nothing => {}
            }
        }
    }
}

// The session that should be waiting (None: none), and the one that is. Starting and stopping
// take a moment, so they happen on their own thread, holding READY.
static WANTED: Mutex<Option<(Tool, String)>> = Mutex::new(None);
static READY: Mutex<Option<Session>> = Mutex::new(None);

/// Starts `tool` ahead of its question; None stops the one waiting.
pub fn prepare(want: Option<(Tool, String)>) {
    {
        let mut wanted = WANTED.lock().unwrap();
        if *wanted == want { return; }
        *wanted = want;
    }
    std::thread::spawn(|| {
        let mut ready = READY.lock().unwrap();
        let want = WANTED.lock().unwrap().clone();
        if ready.as_ref().map(|s| (s.tool, &s.system)) == want.as_ref().map(|w| (w.0, &w.1)) { return; }
        *ready = want.and_then(|(tool, system)| Session::start(tool, &system).ok());
    });
}

/// Asks the waiting session when it is the right one, or a new one.
pub fn ask(tool: Tool, system: &str, messages: &[Value], piece: &mut dyn FnMut(&str) -> bool) -> Result<String, String> {
    let ready = {
        let mut ready = READY.lock().unwrap();
        *WANTED.lock().unwrap() = None;
        ready.take()
    };
    let session = match ready.filter(|s| s.tool == tool && s.system == system) { Some(s) => s, None => Session::start(tool, system)? };
    session.ask(&one_text(messages), piece)
}

/// The tools take one message: a longer conversation is written out in it.
fn one_text(messages: &[Value]) -> String {
    let content = |m: &Value| m["content"].as_str().unwrap_or("").to_string();
    if let [only] = messages { return content(only); }
    let turns: Vec<String> = messages.iter().map(|m| { let role = m["role"].as_str().unwrap_or("user"); format!("<{role}_turn>\n{}\n</{role}_turn>", content(m)) }).collect();
    format!("This is the conversation so far. Reply to its last user turn, with the reply only.\n\n{}", turns.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Lines as the tools really print them (2026-12), shortened.
    #[test]
    fn output_lines() {
        let read = |t: Tool, s: &str| t.read(&serde_json::from_str(s).unwrap());
        assert_eq!(read(Tool::Claude, r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"hi"}}}"#), Event::Text("hi".into()));
        assert_eq!(read(Tool::Claude, r#"{"type":"assistant","message":{}}"#), Event::Nothing);
        assert_eq!(read(Tool::Claude, r#"{"type":"result","is_error":false,"result":"hi there"}"#), Event::Done(Some("hi there".into())));
        assert_eq!(read(Tool::Claude, r#"{"type":"result","is_error":true,"result":"limit reached"}"#), Event::Failed("limit reached".into()));
        assert_eq!(read(Tool::Codex, r#"{"method":"item/agentMessage/delta","params":{"delta":"hi"}}"#), Event::Text("hi".into()));
        assert_eq!(read(Tool::Codex, r#"{"method":"turn/completed","params":{"turn":{"status":"completed"}}}"#), Event::Done(None));
        assert_eq!(read(Tool::Codex, r#"{"method":"turn/completed","params":{"turn":{"status":"failed","error":{"message":"no"}}}}"#), Event::Failed("no".into()));
        assert_eq!(read(Tool::Codex, r#"{"id":2,"error":{"message":"bad"}}"#), Event::Failed("bad".into()));
        assert_eq!(read(Tool::Gemini, r#"{"event":"step_update","step_update":{"step_type":"agent_response","text_delta":"OK"}}"#), Event::Text("OK".into()));
        assert_eq!(read(Tool::Gemini, r#"{"event":"step_update","step_update":{"step_type":"user_input"}}"#), Event::Nothing);
        assert_eq!(read(Tool::Gemini, r#"{"event":"result","result":{"status":"SUCCESS","response":"OK\n"}}"#), Event::Done(Some("OK\n".into())));
    }

    #[test]
    fn conversations() {
        let m = |r: &str, c: &str| json!({"role": r, "content": c});
        assert_eq!(one_text(&[m("user", "fix this")]), "fix this");
        assert!(one_text(&[m("user", "a"), m("assistant", "b"), m("user", "c")]).ends_with("<assistant_turn>\nb\n</assistant_turn>\n<user_turn>\nc\n</user_turn>"));
    }
}
