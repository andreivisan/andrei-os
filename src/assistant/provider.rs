//! Local model servers: which ones are running, what models they have, and one
//! streaming chat call with tools.
//!
//! Two protocols cover what people run at home. Ollama is spoken to natively,
//! because its OpenAI-compatible endpoint cannot set the context size and then
//! loads the model with the largest one it supports (tens of GB for the cache
//! alone). LM Studio, llama.cpp, MLX, Jan and vLLM all speak the OpenAI one.

use std::ops::ControlFlow;
use std::time::Duration;

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    Ollama,
    OpenAi,
}

/// (name, base URL) of servers on their default ports.
const WELL_KNOWN: &[(&str, &str)] = &[
    ("Ollama", "http://127.0.0.1:11434"),
    ("LM Studio", "http://127.0.0.1:1234"),
    ("Jan", "http://127.0.0.1:1337"),
    ("llama.cpp / MLX", "http://127.0.0.1:8080"),
    ("vLLM", "http://127.0.0.1:8000"),
];

#[derive(Debug, Clone, Serialize)]
pub struct Model {
    /// "<base url>#<name>": what the browser sends back to pick this model.
    pub id: String,
    pub name: String,
    pub server: String,
    /// Can call tools, i.e. look things up and change them. None = unknown.
    pub tools: Option<bool>,
    pub thinking: bool,
    /// Can look at pictures. None = unknown.
    pub vision: Option<bool>,
    pub size_gb: Option<f64>,
    /// Already in memory, so the first answer comes quickly.
    pub loaded: bool,
    #[serde(skip)]
    pub base: String,
    #[serde(skip)]
    pub protocol: Protocol,
}

/// Every chat model on every server that answers. A server that is not running
/// is not an error, there is just nothing to list.
pub async fn discover(client: &reqwest::Client, extra: &[String]) -> Vec<Model> {
    let mut servers: Vec<(String, String)> = extra
        .iter()
        .map(|u| u.trim_end_matches('/').trim_end_matches("/v1").to_string())
        .map(|u| (u.split("://").last().unwrap_or(&u).to_string(), u))
        .collect();
    for (name, base) in WELL_KNOWN {
        if !servers.iter().any(|(_, b)| b == base) {
            servers.push((name.to_string(), base.to_string()));
        }
    }
    let probes = servers.iter().map(|(name, base)| async move {
        match ollama_models(client, name, base).await {
            Ok(m) => m,
            Err(_) => openai_models(client, name, base).await.unwrap_or_default(),
        }
    });
    futures_util::future::join_all(probes).await.concat()
}

async fn get_json(client: &reqwest::Client, url: String) -> anyhow::Result<Value> {
    let r = client
        .get(url)
        .timeout(Duration::from_millis(1500))
        .send()
        .await?
        .error_for_status()?;
    Ok(r.json().await?)
}

async fn ollama_models(
    client: &reqwest::Client,
    server: &str,
    base: &str,
) -> anyhow::Result<Vec<Model>> {
    let tags = get_json(client, format!("{base}/api/tags")).await?;
    let list = tags["models"].as_array().context("not Ollama")?;
    let running = get_json(client, format!("{base}/api/ps"))
        .await
        .unwrap_or_default();
    let is_loaded = |name: &str| {
        running["models"]
            .as_array()
            .is_some_and(|l| l.iter().any(|m| m["name"] == name))
    };
    Ok(list
        .iter()
        .filter_map(|m| {
            let name = m["name"].as_str()?;
            let caps: Option<Vec<&str>> = m["capabilities"]
                .as_array()
                .map(|c| c.iter().filter_map(Value::as_str).collect());
            let can = |c: &str| caps.as_ref().map(|l| l.contains(&c));
            // embedding models cannot chat; old Ollamas don't say
            if !can("completion").unwrap_or(!name.contains("embed")) {
                return None;
            }
            Some(Model {
                id: format!("{base}#{name}"),
                name: name.to_string(),
                server: server.to_string(),
                tools: can("tools"),
                thinking: can("thinking").unwrap_or(false),
                vision: can("vision"),
                size_gb: m["size"].as_f64().map(|b| (b / 1e8).round() / 10.0),
                loaded: is_loaded(name),
                base: base.to_string(),
                protocol: Protocol::Ollama,
            })
        })
        .collect())
}

async fn openai_models(
    client: &reqwest::Client,
    server: &str,
    base: &str,
) -> anyhow::Result<Vec<Model>> {
    let v = get_json(client, format!("{base}/v1/models")).await?;
    Ok(v["data"]
        .as_array()
        .context("not a model server")?
        .iter()
        .filter_map(|m| m["id"].as_str())
        .filter(|id| !id.to_lowercase().contains("embed"))
        .map(|id| Model {
            id: format!("{base}#{id}"),
            name: id.to_string(),
            server: server.to_string(),
            tools: None,
            thinking: false,
            vision: None,
            size_gb: None,
            loaded: false,
            base: base.to_string(),
            protocol: Protocol::OpenAi,
        })
        .collect())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

#[derive(Debug, Clone)]
pub struct Msg {
    pub role: Role,
    pub content: String,
    pub tool_calls: Vec<ToolCall>,
    /// For `Role::Tool`: the call this answers.
    pub answers: Option<(String, String)>,
    /// JPEGs, as base64.
    pub images: Vec<String>,
}

impl Msg {
    pub fn new(role: Role, content: impl Into<String>) -> Self {
        Self {
            role,
            content: content.into(),
            tool_calls: vec![],
            answers: None,
            images: vec![],
        }
    }

    fn to_json(&self, protocol: Protocol) -> Value {
        let role = match self.role {
            Role::System => "system",
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Tool => "tool",
        };
        let mut m = json!({ "role": role, "content": self.content });
        if !self.tool_calls.is_empty() {
            m["tool_calls"] = self
                .tool_calls
                .iter()
                .map(|c| match protocol {
                    Protocol::Ollama => {
                        json!({ "id": c.id, "function": { "name": c.name, "arguments": c.arguments } })
                    }
                    // the OpenAI protocol carries the arguments as a string of JSON
                    Protocol::OpenAi => json!({ "id": c.id, "type": "function",
                        "function": { "name": c.name, "arguments": c.arguments.to_string() } }),
                })
                .collect();
        }
        if !self.images.is_empty() {
            match protocol {
                Protocol::Ollama => m["images"] = json!(self.images),
                Protocol::OpenAi => {
                    let mut parts = vec![json!({ "type": "text", "text": self.content })];
                    parts.extend(self.images.iter().map(|i| {
                        json!({ "type": "image_url", "image_url": { "url": format!("data:image/jpeg;base64,{i}") } })
                    }));
                    m["content"] = json!(parts);
                }
            }
        }
        if let Some((id, name)) = &self.answers {
            m["tool_call_id"] = json!(id);
            m["tool_name"] = json!(name);
        }
        m
    }
}

pub struct Request<'a> {
    pub model: &'a Model,
    pub messages: &'a [Msg],
    pub tools: &'a Value,
    pub think: bool,
    pub context: u32,
}

pub enum Delta<'a> {
    Thinking(&'a str),
    Text(&'a str),
}

#[derive(Debug, Default)]
pub struct Reply {
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
    /// The listener went away before the model was done.
    pub cancelled: bool,
}

/// Run one model turn. `on_delta` sees the text as it is generated; when it
/// breaks, the connection is dropped, which makes the server stop generating.
pub async fn chat(
    client: &reqwest::Client,
    req: Request<'_>,
    mut on_delta: impl FnMut(Delta<'_>) -> ControlFlow<()>,
) -> anyhow::Result<Reply> {
    let protocol = req.model.protocol;
    let messages: Vec<Value> = req.messages.iter().map(|m| m.to_json(protocol)).collect();
    let mut body = json!({ "model": req.model.name, "messages": messages, "stream": true });
    if req.model.tools != Some(false) {
        body["tools"] = req.tools.clone();
    }
    let path = match protocol {
        Protocol::Ollama => {
            body["options"] = json!({ "num_ctx": req.context });
            if req.model.thinking {
                body["think"] = json!(req.think);
            }
            "/api/chat"
        }
        Protocol::OpenAi => "/v1/chat/completions",
    };
    let mut resp = client
        .post(format!("{}{path}", req.model.base))
        .json(&body)
        .send()
        .await
        .with_context(|| format!("{} is not answering", req.model.server))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        let detail = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| error_text(&v))
            .unwrap_or(text);
        bail!("{} said {status}: {}", req.model.server, detail.trim());
    }

    let mut acc = Accumulator::new(protocol);
    let mut lines = Lines::default();
    while let Some(chunk) = resp.chunk().await.context("the model stopped mid-answer")? {
        lines.push(&chunk);
        while let Some(line) = lines.next() {
            if acc.line(&line, &mut on_delta)?.is_break() {
                acc.reply.cancelled = true;
                return Ok(acc.reply);
            }
        }
    }
    if let Some(rest) = lines.rest() {
        let _ = acc.line(&rest, &mut on_delta)?;
    }
    acc.finish()
}

fn error_text(v: &Value) -> Option<String> {
    let e = &v["error"];
    e.as_str()
        .or_else(|| e["message"].as_str())
        .map(str::to_string)
}

/// Network chunks -> lines. A chunk can end anywhere, even inside a character,
/// so only complete lines are decoded.
#[derive(Default)]
struct Lines {
    buf: Vec<u8>,
}

impl Lines {
    fn push(&mut self, chunk: &[u8]) {
        self.buf.extend_from_slice(chunk);
    }
    fn next(&mut self) -> Option<String> {
        let end = self.buf.iter().position(|b| *b == b'\n')?;
        let line: Vec<u8> = self.buf.drain(..=end).collect();
        Some(String::from_utf8_lossy(&line).trim().to_string())
    }
    fn rest(&mut self) -> Option<String> {
        let s = String::from_utf8_lossy(&std::mem::take(&mut self.buf))
            .trim()
            .to_string();
        (!s.is_empty()).then_some(s)
    }
}

struct Accumulator {
    protocol: Protocol,
    reply: Reply,
    /// OpenAI streams a call's arguments in pieces: (id, name, JSON so far).
    partial: Vec<(String, String, String)>,
    split: ThinkSplitter,
}

impl Accumulator {
    fn new(protocol: Protocol) -> Self {
        Self {
            protocol,
            reply: Reply::default(),
            partial: vec![],
            split: ThinkSplitter::default(),
        }
    }

    fn line(
        &mut self,
        line: &str,
        on_delta: &mut impl FnMut(Delta<'_>) -> ControlFlow<()>,
    ) -> anyhow::Result<ControlFlow<()>> {
        let data = match self.protocol {
            Protocol::Ollama => line,
            // server-sent events: other fields and comments don't matter here
            Protocol::OpenAi => line.strip_prefix("data:").map(str::trim).unwrap_or(""),
        };
        if data.is_empty() || data == "[DONE]" {
            return Ok(ControlFlow::Continue(()));
        }
        let v: Value = serde_json::from_str(data).context("unreadable answer from the model")?;
        if let Some(e) = error_text(&v) {
            bail!("the model failed: {e}");
        }
        let m = match self.protocol {
            Protocol::Ollama => &v["message"],
            Protocol::OpenAi => &v["choices"][0]["delta"],
        };
        for field in ["thinking", "reasoning_content", "reasoning"] {
            if let Some(t) = m[field].as_str().filter(|t| !t.is_empty())
                && on_delta(Delta::Thinking(t)).is_break()
            {
                return Ok(ControlFlow::Break(()));
            }
        }
        if let Some(t) = m["content"].as_str().filter(|t| !t.is_empty()) {
            for (thinking, piece) in self.split.push(t) {
                let flow = if thinking {
                    on_delta(Delta::Thinking(&piece))
                } else {
                    self.reply.text.push_str(&piece);
                    on_delta(Delta::Text(&piece))
                };
                if flow.is_break() {
                    return Ok(ControlFlow::Break(()));
                }
            }
        }
        for c in m["tool_calls"].as_array().into_iter().flatten() {
            self.tool_call(c);
        }
        Ok(ControlFlow::Continue(()))
    }

    fn tool_call(&mut self, c: &Value) {
        let f = &c["function"];
        let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
        // Ollama sends whole calls with the arguments as an object
        if f["arguments"].is_object() {
            self.partial
                .push((text(&c["id"]), text(&f["name"]), f["arguments"].to_string()));
            return;
        }
        let i = c["index"].as_u64().unwrap_or(0) as usize;
        // a server cannot make us allocate by sending a huge index
        if i > self.partial.len() {
            return;
        }
        if i == self.partial.len() {
            self.partial.push(Default::default());
        }
        let p = &mut self.partial[i];
        p.0.push_str(&text(&c["id"]));
        p.1.push_str(&text(&f["name"]));
        p.2.push_str(&text(&f["arguments"]));
    }

    fn finish(mut self) -> anyhow::Result<Reply> {
        if let Some(rest) = self.split.finish() {
            self.reply.text.push_str(&rest);
        }
        self.reply.tool_calls = self
            .partial
            .into_iter()
            .enumerate()
            .map(|(i, (id, name, args))| ToolCall {
                id: if id.is_empty() {
                    format!("call_{i}")
                } else {
                    id
                },
                name,
                // Broken JSON becomes a string, which every tool refuses with
                // a message the model can act on.
                arguments: if args.trim().is_empty() {
                    json!({})
                } else {
                    serde_json::from_str(&args).unwrap_or(Value::String(args))
                },
            })
            .collect();
        Ok(self.reply)
    }
}

/// Some servers leave a reasoning model's `<think>…</think>` in the answer.
/// Splits it off while streaming, even when a tag spans two chunks.
#[derive(Default)]
struct ThinkSplitter {
    state: ThinkState,
    held: String,
}

#[derive(Default, PartialEq)]
enum ThinkState {
    #[default]
    Start,
    Inside,
    Answer,
}

impl ThinkSplitter {
    /// (is_thinking, text) pieces ready to show.
    fn push(&mut self, t: &str) -> Vec<(bool, String)> {
        const OPEN: &str = "<think>";
        const CLOSE: &str = "</think>";
        if self.state == ThinkState::Answer {
            return vec![(false, t.to_string())];
        }
        self.held.push_str(t);
        let mut out = vec![];
        if self.state == ThinkState::Start {
            let s = self.held.trim_start();
            if let Some(rest) = s.strip_prefix(OPEN) {
                self.held = rest.to_string();
                self.state = ThinkState::Inside;
            } else if OPEN.starts_with(s) {
                return out; // could still become the tag
            } else {
                self.state = ThinkState::Answer;
                out.push((false, std::mem::take(&mut self.held)));
                return out;
            }
        }
        if let Some(i) = self.held.find(CLOSE) {
            let answer = self.held[i + CLOSE.len()..].trim_start().to_string();
            self.held.truncate(i);
            out.push((true, std::mem::take(&mut self.held)));
            self.state = ThinkState::Answer;
            out.push((false, answer));
        } else {
            // keep back a possible beginning of the closing tag
            let keep = (1..CLOSE.len())
                .rev()
                .find(|n| self.held.ends_with(&CLOSE[..*n]))
                .unwrap_or(0);
            let tail = self.held.split_off(self.held.len() - keep);
            out.push((true, std::mem::replace(&mut self.held, tail)));
        }
        out.retain(|(_, s)| !s.is_empty());
        out
    }

    fn finish(&mut self) -> Option<String> {
        let rest = std::mem::take(&mut self.held);
        (self.state == ThinkState::Start && !rest.is_empty()).then_some(rest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(protocol: Protocol, wire: &str, chunk: usize) -> (Reply, String) {
        let mut acc = Accumulator::new(protocol);
        let mut lines = Lines::default();
        let mut thinking = String::new();
        let mut on = |d: Delta<'_>| {
            if let Delta::Thinking(t) = d {
                thinking.push_str(t);
            }
            ControlFlow::Continue(())
        };
        for c in wire.as_bytes().chunks(chunk) {
            lines.push(c);
            while let Some(l) = lines.next() {
                let _ = acc.line(&l, &mut on).unwrap();
            }
        }
        (acc.finish().unwrap(), thinking)
    }

    #[test]
    fn ollama_stream_at_any_chunk_size() {
        let wire = concat!(
            r#"{"message":{"role":"assistant","content":"","thinking":"hm"},"done":false}"#,
            "\n",
            r#"{"message":{"role":"assistant","content":"Bună, "},"done":false}"#,
            "\n",
            r#"{"message":{"role":"assistant","content":"știu"},"done":false}"#,
            "\n",
            r#"{"message":{"content":"","tool_calls":[{"id":"c1","function":{"index":0,"name":"list_tasks","arguments":{"view":"today"}}}]},"done":false}"#,
            "\n",
            r#"{"message":{"content":""},"done":true}"#,
            "\n",
        );
        for size in [1, 3, 7, 4096] {
            let (r, thinking) = run(Protocol::Ollama, wire, size);
            assert_eq!(r.text, "Bună, știu");
            assert_eq!(thinking, "hm");
            assert_eq!(r.tool_calls[0].arguments, json!({"view": "today"}));
        }
    }

    #[test]
    fn openai_stream_joins_argument_pieces_of_parallel_calls() {
        let d = |v: Value| format!("data: {}\n\n", json!({"choices": [{"delta": v}]}));
        let wire = [
            ": keep-alive\n\n".to_string(),
            d(json!({"content": "Ok"})),
            d(json!({"tool_calls": [{"index": 0, "id": "a", "function": {"name": "read_note", "arguments": "{\"sl"}}]})),
            d(json!({"tool_calls": [{"index": 0, "function": {"arguments": "ug\":\"x\"}"}}]})),
            d(json!({"tool_calls": [{"index": 1, "id": "b", "function": {"name": "list_tasks", "arguments": ""}}]})),
            d(json!({"tool_calls": [{"index": 9_000_000, "id": "z", "function": {"name": "nope"}}]})),
            "data: [DONE]\n\n".to_string(),
        ]
        .concat();
        let (r, _) = run(Protocol::OpenAi, &wire, 5);
        assert_eq!(r.text, "Ok");
        assert_eq!(r.tool_calls.len(), 2);
        assert_eq!(r.tool_calls[0].arguments, json!({"slug": "x"}));
        assert_eq!(r.tool_calls[1].arguments, json!({}));
    }

    #[test]
    fn think_tags_are_split_off() {
        for size in [1, 4, 100] {
            let mut s = ThinkSplitter::default();
            let (mut think, mut text) = (String::new(), String::new());
            for c in "<think>a < b</think>\n\nSo <b>".as_bytes().chunks(size) {
                for (t, p) in s.push(std::str::from_utf8(c).unwrap()) {
                    if t { think += &p } else { text += &p }
                }
            }
            assert_eq!(think, "a < b");
            assert_eq!(text.trim_start(), "So <b>");
        }
        let mut s = ThinkSplitter::default();
        assert!(s.push("<th").is_empty());
        assert_eq!(s.finish().as_deref(), Some("<th"));
    }

    #[test]
    fn a_server_error_in_the_stream_is_an_error() {
        let mut acc = Accumulator::new(Protocol::Ollama);
        let e = acc.line(r#"{"error":"out of memory"}"#, &mut |_| {
            ControlFlow::Continue(())
        });
        assert!(e.unwrap_err().to_string().contains("out of memory"));
    }
}
