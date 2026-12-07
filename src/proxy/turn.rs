//! Assemble bounded tool arguments by provider indexes. Text is counted and
//! discarded unless advisory analysis explicitly enables bounded visible text.
use super::{config::Dialect, dialect::usage_counts};
use crate::{detector::Tool, state::StreamMetrics};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Instant,
};

type Result<T> = std::result::Result<T, &'static str>;
const MAX_SLOTS: usize = 128;
const MAX_ARGUMENT_BYTES: usize = 256 * 1024;

#[derive(Default)]
struct Pending {
    id: Option<String>,
    name: String,
    args: String,
    initial: Option<Value>,
}

pub(super) struct Turn {
    pub components: crate::pricing::Components,
    pub origins: Option<crate::retry::Origins>,
    pub visible: Option<crate::semantic::Text>,
    visible_blocks: BTreeSet<u64>,
    pub metrics: StreamMetrics,
    pub completed: Vec<Tool>,
    start: Instant,
    pub final_output: Option<u32>,
    pub output_has_media: bool,
    dialect: Dialect,
    pending: BTreeMap<(u64, u64), Pending>,
    blocks: BTreeSet<u64>,
    retained: usize,
    saw_start: bool,
    usage: serde_json::Map<String, Value>,
}
impl Turn {
    pub fn new(dialect: Dialect, start: Instant, semantic: bool) -> Self {
        Self {
            components: Default::default(),
            origins: None,
            visible: semantic.then(Default::default),
            visible_blocks: Default::default(),
            dialect,
            start,
            final_output: None,
            output_has_media: false,
            metrics: Default::default(),
            completed: Vec::new(),
            pending: Default::default(),
            blocks: Default::default(),
            retained: 0,
            saw_start: false,
            usage: Default::default(),
        }
    }
    fn content(&mut self, bytes: usize) {
        if bytes > 0 {
            self.metrics
                .ttft_us
                .get_or_insert_with(|| self.start.elapsed().as_micros() as u64);
            self.metrics.output_bytes_observed += bytes as u64;
        }
    }
    fn usage(&mut self, value: &Value) -> Result<()> {
        // Providers report snapshots. Merge only billing fields, so a later
        // output-only message_delta leaves the input and cache counts intact.
        for field in [
            "input_tokens",
            "output_tokens",
            "cache_read_input_tokens",
            "cache_creation_input_tokens",
            "prompt_tokens",
            "completion_tokens",
        ] {
            if let Some(n) = value.get(field) {
                if !n.is_u64() {
                    return Err("invalid stream usage");
                }
                self.usage.insert(field.into(), n.clone());
            }
        }
        for key in [
            "prompt_tokens_details",
            "completion_tokens_details",
            "cache_creation",
        ] {
            if let Some(v) = value.get(key) {
                self.usage.insert(key.into(), v.clone());
            }
        }
        let billing = Value::Object(self.usage.clone());
        let previous = self.components.limitation.take();
        self.components = super::dialect::components(self.dialect, &billing)?;
        if let Some(reason) = super::dialect::billing_limitation(value)
            .or_else(|| super::dialect::unrecognized_usage(value))
        {
            self.components.limitation = Some(reason.into());
        }
        self.components.limitation = self.components.limitation.take().or(previous);
        let (i, o) = usage_counts(self.dialect, &billing)?;
        self.metrics.reported_input = i;
        self.metrics.reported_output = o;
        Ok(())
    }
    fn fragment(
        &mut self,
        key: (u64, u64),
        name: &str,
        args: &str,
        initial: Option<&Value>,
    ) -> Result<()> {
        let initial_len = initial.map(|v| v.to_string().len()).unwrap_or_default();
        let size = name.len() + args.len();
        self.content(size);
        self.retained += size + initial_len;
        if self.retained > MAX_ARGUMENT_BYTES {
            return Err("stream tool argument analysis limit");
        }
        if !self.pending.contains_key(&key)
            && self.completed.len() + self.pending.len() >= MAX_SLOTS
        {
            return Err("stream tool count limit");
        }
        let slot = self.pending.entry(key).or_default();
        slot.name.push_str(name);
        slot.args.push_str(args);
        if let Some(input) = initial {
            slot.initial = Some(input.clone())
        }
        Ok(())
    }
    fn bind_id(&mut self, key: (u64, u64), value: &Value) {
        if self.origins.is_some()
            && !value.is_null()
            && let Some(slot) = self.pending.get_mut(&key)
        {
            let id = value.as_str().filter(|s| s.len() <= 256).unwrap_or("");
            if slot.id.as_ref().is_some_and(|previous| previous != id) {
                slot.id = Some(String::new());
            } else {
                slot.id = Some(id.to_owned());
            }
        }
    }
    fn finish_tool(&mut self, key: (u64, u64)) -> Result<()> {
        let slot = &self.pending[&key];
        if slot.name.is_empty() {
            return Err("missing streamed tool name");
        }
        let args = if slot.args.is_empty() {
            slot.initial
                .clone()
                .ok_or("incomplete streamed tool arguments")?
        } else {
            serde_json::from_str(&slot.args).map_err(|_| "invalid streamed tool arguments")?
        };
        let slot = self.pending.remove(&key).unwrap();
        if slot.args.is_empty() {
            self.content(args.to_string().len())
        }
        if let Some(ids) = &mut self.origins {
            ids.push(slot.id.as_deref())
        }
        self.completed.push(Tool {
            name: slot.name,
            args,
        });
        Ok(())
    }
    fn chat(&mut self, v: &Value) -> Result<()> {
        if let Some(reason) = super::dialect::billing_limitation(v) {
            self.components.limitation = Some(reason.into());
        }
        self.usage(&v["usage"])?;
        self.final_output = self.metrics.reported_output;
        if let Some(choices) = v.get("choices") {
            for choice in choices.as_array().ok_or("invalid streamed choices")? {
                let index = choice["index"].as_u64().ok_or("missing choice index")?;
                let delta = &choice["delta"];
                if index == 0
                    && let Some(t) = &mut self.visible
                {
                    super::dialect::chat_text(t, delta);
                    if matches!(
                        choice["finish_reason"].as_str(),
                        Some("length" | "content_filter")
                    ) {
                        t.incomplete();
                    }
                }
                self.output_has_media |= super::dialect::contains_media(delta);
                for key in ["content", "refusal", "reasoning_content"] {
                    if let Some(s) = delta[key].as_str() {
                        self.content(s.len());
                    }
                }
                if let Some(calls) = delta["tool_calls"].as_array() {
                    for t in calls {
                        let tool = t["index"].as_u64().ok_or("missing tool index")?;
                        let f = &t["function"];
                        self.fragment(
                            (index, tool),
                            field(f, "name")?,
                            field(f, "arguments")?,
                            None,
                        )?;
                        self.bind_id((index, tool), &t["id"]);
                    }
                } else if !delta["tool_calls"].is_null() {
                    return Err("invalid streamed tool calls");
                }
                if let Some(f) = delta.get("function_call").filter(|v| !v.is_null()) {
                    self.fragment((index, 0), field(f, "name")?, field(f, "arguments")?, None)?;
                }
                if choice["finish_reason"].is_string() {
                    let keys: Vec<_> = self
                        .pending
                        .range((index, 0)..=(index, u64::MAX))
                        .map(|(k, _)| *k)
                        .collect();
                    for k in keys {
                        self.finish_tool(k)?;
                    }
                }
            }
        }
        Ok(())
    }
    fn anthropic(&mut self, kind: &str, v: &Value) -> Result<bool> {
        match kind {
            "message_start" => {
                self.saw_start = true;
                if v["message"]["role"]
                    .as_str()
                    .is_some_and(|r| r != "assistant")
                    && let Some(t) = &mut self.visible
                {
                    t.incomplete();
                }
                self.usage(&v["message"]["usage"])?;
            }
            "content_block_start" => {
                let idx = index(v)?;
                if self.blocks.len() >= MAX_SLOTS || !self.blocks.insert(idx) {
                    return Err("stream block limit or duplicate index");
                }
                let b = &v["content_block"];
                self.output_has_media |= super::dialect::contains_media(b);
                match b["type"].as_str() {
                    Some("tool_use" | "server_tool_use") => {
                        self.fragment((0, idx), field(b, "name")?, "", b.get("input"))?;
                        if b["type"] == "tool_use" {
                            self.bind_id((0, idx), &b["id"]);
                        }
                    }
                    Some("text") => {
                        let s = field(b, "text")?;
                        self.content(s.len());
                        if let Some(t) = &mut self.visible {
                            self.visible_blocks.insert(idx);
                            t.push(" ");
                            t.push(s);
                        }
                    }
                    _ => (),
                }
            }
            "content_block_delta" => {
                let idx = index(v)?;
                if !self.blocks.contains(&idx) {
                    return Err("delta for unopened block");
                }
                let d = &v["delta"];
                match d["type"].as_str() {
                    Some("text_delta") => {
                        let s = field(d, "text")?;
                        self.content(s.len());
                        if self.visible_blocks.contains(&idx)
                            && let Some(t) = &mut self.visible
                        {
                            t.push(s)
                        }
                    }
                    Some("thinking_delta") => self.content(field(d, "thinking")?.len()),
                    Some("input_json_delta") => {
                        if !self.pending.contains_key(&(0, idx)) {
                            return Err("arguments for unopened tool");
                        }
                        self.fragment(
                            (0, idx),
                            "",
                            d["partial_json"]
                                .as_str()
                                .ok_or("missing argument fragment")?,
                            None,
                        )?;
                    }
                    _ => (),
                }
            }
            "content_block_stop" => {
                let idx = index(v)?;
                self.visible_blocks.remove(&idx);
                if !self.blocks.remove(&idx) {
                    return Err("stop for unopened block");
                }
                if self.pending.contains_key(&(0, idx)) {
                    self.finish_tool((0, idx))?;
                }
            }
            "message_delta" => {
                if matches!(
                    v["delta"]["stop_reason"].as_str(),
                    Some("max_tokens" | "model_context_window_exceeded")
                ) && let Some(t) = &mut self.visible
                {
                    t.incomplete();
                }
                self.usage(&v["usage"])?;
                if v["usage"].get("output_tokens").is_some() {
                    self.final_output = self.metrics.reported_output;
                }
            }
            "message_stop" => {
                if !self.blocks.is_empty() || !self.saw_start {
                    return Err("incomplete Anthropic message");
                }
                return Ok(true);
            }
            _ => (),
        }
        Ok(false)
    }
    pub fn event(&mut self, raw: &[u8]) -> Result<bool> {
        let raw = std::str::from_utf8(raw).map_err(|_| "invalid SSE UTF-8")?;
        let mut data = String::new();
        let mut event = "";
        let mut has_data = false;
        for line in raw.lines() {
            let (key, value) = line.split_once(':').unwrap_or((line, ""));
            let value = value.strip_prefix(' ').unwrap_or(value);
            match key {
                "event" => event = value,
                "data" => {
                    if has_data {
                        data.push('\n')
                    }
                    data.push_str(value);
                    has_data = true;
                }
                _ => (),
            }
        }
        if event == "error" {
            return Err("upstream SSE error event");
        }
        if !has_data
            || !matches!(
                event,
                "" | "message"
                    | "message_start"
                    | "content_block_start"
                    | "content_block_delta"
                    | "content_block_stop"
                    | "message_delta"
                    | "message_stop"
            )
        {
            return Ok(false);
        }
        if self.dialect == Dialect::Openai && data.trim() == "[DONE]" {
            for key in self.pending.keys().copied().collect::<Vec<_>>() {
                self.finish_tool(key)?;
            }
            return Ok(true);
        }
        let v: Value = serde_json::from_str(&data).map_err(|_| "invalid SSE JSON")?;
        if !v["error"].is_null() || v["type"] == "error" {
            return Err("upstream SSE error event");
        }
        match self.dialect {
            Dialect::Openai => {
                self.chat(&v)?;
                Ok(false)
            }
            Dialect::Anthropic => self.anthropic(v["type"].as_str().unwrap_or(event), &v),
        }
    }
    pub fn stop_clock(&mut self) {
        self.metrics.duration_us = self.start.elapsed().as_micros() as u64;
        self.metrics.completed_tools = self.completed.len();
        self.metrics.pending_tools = self.pending.len();
    }
}
fn field<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    match v.get(k) {
        None | Some(Value::Null) => Ok(""),
        Some(s) => s.as_str().ok_or("invalid streamed text fragment"),
    }
}
fn index(v: &Value) -> Result<u64> {
    v["index"].as_u64().ok_or("missing content block index")
}

#[cfg(test)]
mod semantic_tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn chat_deltas_form_one_choice_zero_turn() {
        let mut t = Turn::new(Dialect::Openai, Instant::now(), true);
        for s in ["join", "ed"] {
            let event = json!({"choices":[{"index":1,"delta":{"content":"other"}},{"index":0,"delta":{"content":s,"reasoning_content":"secret"}}]});
            assert!(!t.event(format!("data: {event}\n\n").as_bytes()).unwrap());
        }
        assert!(t.event(b"data: [DONE]\n\n").unwrap());
        assert_eq!(t.visible.unwrap().visible(), Ok("joined"));
    }
    #[test]
    fn messages_deltas_assemble_only_visible_blocks() {
        let mut t = Turn::new(Dialect::Anthropic, Instant::now(), true);
        for v in [
            json!({"type":"message_start"}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":"a"}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"b"}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"content_block_start","index":1,"content_block":{"type":"thinking"}}),
            json!({"type":"content_block_delta","index":1,"delta":{"type":"thinking_delta","thinking":"secret"}}),
            json!({"type":"content_block_stop","index":1}),
        ] {
            assert!(!t.event(format!("data: {v}\n\n").as_bytes()).unwrap());
        }
        assert!(t.event(br#"data: {"type":"message_stop"}"#).unwrap());
        assert_eq!(t.visible.unwrap().visible(), Ok("ab"));
    }
}
