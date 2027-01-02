//! The two formats that AI services speak: how a request is written and how a reply is read.
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Map, Value, json};

use super::{
    endpoint::{Endpoint, Provider},
    journal::Usage,
    outbound::{Item, Outbound},
    picture::Picture,
    stream::Finish,
    tools::{Call, Original, Tool},
};
use crate::i18n::tr;

/// Thinking counts towards this limit, and current models think unless told not to.
pub(super) const ANTHROPIC_MAX_TOKENS: u32 = 16_000;
/// More calls than this in one reply are a fault of the model.
const MAX_CALLS: usize = 32;
/// Limits what is kept for the next request: thoughts, signatures and arguments.
const MAX_KEPT_BYTES: usize = 1024 * 1024;
const MAX_TOOL_NAME: usize = 64;

/// Numbers calls that the service gave no id.
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// The body of a request.
pub(super) fn body(endpoint: &Endpoint, model: &str, outbound: &Outbound) -> Value {
    match endpoint.provider {
        Provider::ChatCompletions => {
            let mut messages = vec![json!({"role": "system", "content": outbound.system()})];
            messages.extend(outbound.items().iter().flat_map(chat_messages));
            let mut body = json!({"model": model, "stream": true, "messages": messages});
            if !outbound.tools().is_empty() {
                body["tools"] = outbound.tools().iter().map(chat_tool).collect();
            }
            // Other services can refuse a request with a field that they do not know.
            if endpoint.reports_usage_on_request() {
                body["stream_options"] = json!({"include_usage": true});
            }
            body
        }
        Provider::Anthropic => {
            let mut body = json!({
                "model": model,
                "stream": true,
                "max_tokens": ANTHROPIC_MAX_TOKENS,
                "system": outbound.system(),
                "messages": anthropic_messages(outbound.items()),
            });
            if !outbound.tools().is_empty() {
                body["tools"] = outbound.tools().iter().map(anthropic_tool).collect();
                // Each step repeats everything before it. Other services may not know the field.
                if endpoint.is_anthropic() {
                    body["cache_control"] = json!({"type": "ephemeral"});
                }
            }
            body
        }
    }
}

fn chat_tool(tool: &Tool) -> Value {
    json!({"type": "function", "function": {
        "name": tool.name, "description": tool.description, "parameters": tool.arguments,
    }})
}

fn anthropic_tool(tool: &Tool) -> Value {
    json!({
        "name": tool.name, "description": tool.description, "input_schema": tool.arguments,
    })
}

fn chat_messages(item: &Item) -> Vec<Value> {
    match item {
        Item::User { text, pictures } if pictures.is_empty() => {
            vec![json!({"role": "user", "content": text})]
        }
        Item::User { text, pictures } => {
            let pictures = pictures.iter().map(|picture| {
                let url = format!("data:{};base64,{}", picture.media(), encoded(picture));
                json!({"type": "image_url", "image_url": {"url": url}})
            });
            let text = json!({"type": "text", "text": text});
            let content = pictures.chain([text]).collect::<Vec<_>>();
            vec![json!({"role": "user", "content": content})]
        }
        Item::Assistant {
            original: Some(original),
            ..
        } => vec![original.message().clone()],
        Item::Assistant { text, calls, .. } => {
            let mut message = json!({"role": "assistant", "content": text});
            if !calls.is_empty() {
                message["tool_calls"] = calls.iter().map(|call| chat_call(call, None)).collect();
            }
            vec![message]
        }
        Item::Results(results) => results
            .iter()
            .map(|(id, text)| json!({"role": "tool", "tool_call_id": id, "content": text}))
            .collect(),
    }
}

fn encoded(picture: &Picture) -> String {
    STANDARD.encode(picture.bytes())
}

fn chat_call(call: &Call, extra: Option<&Value>) -> Value {
    let mut value = json!({"id": call.id, "type": "function", "function": {
        "name": call.name, "arguments": call.sent_arguments(),
    }});
    if let Some(extra) = extra {
        value["extra_content"] = extra.clone();
    }
    value
}

/// Results have to be the first content of the message after the calls, so that a note after them
/// belongs to the same message.
fn anthropic_messages(items: &[Item]) -> Vec<Value> {
    let mut messages: Vec<Value> = Vec::with_capacity(items.len());
    let mut after_results = false;
    for item in items {
        match item {
            Item::User { text, pictures } => {
                let last = messages
                    .last_mut()
                    .and_then(|message| message["content"].as_array_mut())
                    .filter(|_| after_results);
                let blocks = pictures
                    .iter()
                    .map(|picture| {
                        json!({"type": "image", "source": {
                            "type": "base64", "media_type": picture.media(),
                            "data": encoded(picture),
                        }})
                    })
                    .chain([json!({"type": "text", "text": text})]);
                match last {
                    Some(content) => content.extend(blocks),
                    None if !pictures.is_empty() => {
                        let content = blocks.collect::<Vec<_>>();
                        messages.push(json!({"role": "user", "content": content}));
                    }
                    None => messages.push(json!({"role": "user", "content": text})),
                }
            }
            Item::Assistant {
                original: Some(original),
                ..
            } => messages.push(original.message().clone()),
            Item::Assistant { text, calls, .. } if calls.is_empty() => {
                messages.push(json!({"role": "assistant", "content": text}));
            }
            Item::Assistant { text, calls, .. } => {
                let mut content = Vec::with_capacity(calls.len() + 1);
                if !text.trim().is_empty() {
                    content.push(json!({"type": "text", "text": text}));
                }
                content.extend(calls.iter().map(anthropic_call));
                messages.push(json!({"role": "assistant", "content": content}));
            }
            Item::Results(results) => {
                let content = results
                    .iter()
                    .map(|(id, text)| {
                        json!({"type": "tool_result", "tool_use_id": id, "content": text})
                    })
                    .collect::<Vec<_>>();
                messages.push(json!({"role": "user", "content": content}));
            }
        }
        after_results = matches!(item, Item::Results(_));
    }
    messages
}

fn anthropic_call(call: &Call) -> Value {
    json!({
        "type": "tool_use", "id": call.id, "name": call.name,
        "input": call.object().unwrap_or_default(),
    })
}

/// What one event of either format means.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Piece {
    pub text: Option<String>,
    /// What the model thinks before it answers.
    pub thought: Option<String>,
    pub finish: Option<Finish>,
    pub usage: Usage,
}

/// Reads the events of one reply and puts together what is spread over several of them.
#[derive(Debug)]
pub(super) struct Reader {
    provider: Provider,
    kept: usize,
    calls: Vec<Draft>,
    /// The thoughts of a chat completions service, which some want back.
    thoughts: Option<String>,
    text: String,
    /// The content blocks of an Anthropic reply.
    blocks: Vec<(u64, Value)>,
}

/// A call that is still arriving.
#[derive(Debug, Default)]
struct Draft {
    /// The number of the call, or of its content block.
    index: Option<u64>,
    id: String,
    name: String,
    arguments: String,
    extra: Option<Value>,
}

impl Reader {
    pub(super) fn new(provider: Provider) -> Self {
        Self {
            provider,
            kept: 0,
            calls: Vec::new(),
            thoughts: None,
            text: String::new(),
            blocks: Vec::new(),
        }
    }

    pub(super) fn event(&mut self, data: &str) -> Result<Piece> {
        if self.provider == Provider::ChatCompletions && data.trim() == "[DONE]" {
            return Ok(Piece {
                finish: Some(Finish::Complete),
                ..Piece::default()
            });
        }
        if data.trim().is_empty() {
            return Ok(Piece::default());
        }
        let value: Value = serde_json::from_str(data).context(tr("AI 服务返回的 JSON 无效"))?;
        check_error(&value)?;
        match self.provider {
            Provider::ChatCompletions => self.chat(&value, "/choices/0/delta"),
            Provider::Anthropic => self.anthropic_event(&value),
        }
    }

    /// Reads a reply that came as one object.
    pub(super) fn whole(&mut self, body: &[u8]) -> Result<Piece> {
        let value: Value = serde_json::from_slice(body).context(tr("AI 服务返回的 JSON 无效"))?;
        check_error(&value)?;
        if self.provider == Provider::ChatCompletions {
            return self.chat(&value, "/choices/0/message");
        }
        let blocks = value.get("content").and_then(Value::as_array);
        let (mut texts, mut thoughts) = (Vec::new(), Vec::new());
        for (index, block) in (0_u64..).zip(blocks.into_iter().flatten()) {
            texts.extend(text_at(block, "/text"));
            thoughts.extend(text_at(block, "/thinking"));
            self.begin_block(index, block)?;
        }
        Ok(Piece {
            text: (!texts.is_empty()).then(|| texts.join("\n")),
            thought: (!thoughts.is_empty()).then(|| thoughts.join("\n")),
            finish: text_at(&value, "/stop_reason").map(|reason| self.anthropic_finish(&reason)),
            usage: value.get("usage").map(anthropic_usage).unwrap_or_default(),
        })
    }

    pub(super) fn has_calls(&self) -> bool {
        !self.calls.is_empty()
    }

    /// The calls of a complete reply, and the message to send back with the next request.
    ///
    /// # Errors
    /// Returns an error if a call has no usable name, because services refuse to take it back.
    pub(super) fn finish(mut self) -> Result<(Vec<Call>, Original)> {
        for draft in &mut self.calls {
            let named = (1..=MAX_TOOL_NAME).contains(&draft.name.len())
                && draft
                    .name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
            ensure!(named, tr("模型请求的步骤格式无效"));
            if draft.id.is_empty() {
                let number = NEXT_ID.fetch_add(1, Ordering::Relaxed);
                draft.id = format!("call_{number}");
            }
        }
        let original = match self.provider {
            Provider::ChatCompletions => self.chat_original(),
            Provider::Anthropic => self.anthropic_original(),
        };
        let calls = self.calls.into_iter().map(Call::from).collect();
        Ok((calls, Original::new(original)))
    }

    fn chat_original(&self) -> Value {
        let mut message = json!({"role": "assistant", "content": self.text});
        if !self.calls.is_empty() {
            message["tool_calls"] = self
                .calls
                .iter()
                .map(|draft| chat_call(&Call::from(draft), draft.extra.as_ref()))
                .collect();
        }
        if let Some(thoughts) = &self.thoughts {
            message["reasoning_content"] = json!(thoughts);
        }
        message
    }

    fn anthropic_original(&self) -> Value {
        let content = self.blocks.iter().filter_map(|(index, block)| {
            let draft = self.calls.iter().find(|call| call.index == Some(*index));
            match (draft, text_at(block, "/type").as_deref()) {
                (Some(draft), _) => Some(anthropic_call(&Call::from(draft))),
                // An empty text is refused.
                (None, Some("text")) if text_at(block, "/text").is_none() => None,
                (None, _) => Some(block.clone()),
            }
        });
        json!({"role": "assistant", "content": content.collect::<Vec<_>>()})
    }

    fn keep(&mut self, bytes: usize) -> Result<()> {
        self.kept = self.kept.saturating_add(bytes);
        ensure!(self.kept <= MAX_KEPT_BYTES, tr("模型回复超过 1 MiB"));
        Ok(())
    }

    fn chat(&mut self, value: &Value, message: &str) -> Result<Piece> {
        let message = value.pointer(message).unwrap_or(&Value::Null);
        let text = text_at(message, "/content");
        if let Some(text) = &text {
            self.keep(text.len())?;
            self.text.push_str(text);
        }
        if let Some(thoughts) = message.get("reasoning_content").and_then(Value::as_str) {
            self.keep(thoughts.len())?;
            self.thoughts.get_or_insert_default().push_str(thoughts);
        }
        // Some services have another name for the thoughts, and do not want them back.
        let thought = text_at(message, "/reasoning_content").or(text_at(message, "/reasoning"));
        for call in message
            .get("tool_calls")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            self.chat_call(call)?;
        }
        Ok(Piece {
            text,
            thought,
            finish: self.chat_finish(value),
            usage: chat_usage(value),
        })
    }

    /// Adds a piece of a call. Services differ: some send no number, some send whole calls that
    /// all have the number 0, and some send the arguments as an object.
    fn chat_call(&mut self, piece: &Value) -> Result<()> {
        let index = piece.get("index").and_then(Value::as_u64);
        let id = text_at(piece, "/id").unwrap_or_default();
        let name = text_at(piece, "/function/name").unwrap_or_default();
        let arguments = match piece.pointer("/function/arguments") {
            Some(Value::String(text)) => text.clone(),
            None | Some(Value::Null) => String::new(),
            Some(object) => object.to_string(),
        };
        let extra = piece.get("extra_content").filter(|extra| !extra.is_null());
        let extra_bytes = extra.map_or(0, |extra| extra.to_string().len());
        self.keep(id.len() + name.len() + arguments.len() + extra_bytes)?;
        let known = match index {
            Some(_) => self.calls.iter().rposition(|call| call.index == index),
            None => self.calls.len().checked_sub(1).filter(|_| name.is_empty()),
        };
        let known = known
            .and_then(|at| self.calls.get_mut(at))
            .filter(|call| id.is_empty() || call.id == id || call.id.is_empty());
        let draft = match known {
            Some(draft) => draft,
            None => self.begin_call(index)?,
        };
        if draft.id.is_empty() {
            draft.id = id;
        }
        // Some services repeat the name with every piece.
        if draft.name != name {
            draft.name.push_str(&name);
        }
        draft.arguments.push_str(&arguments);
        if let Some(extra) = extra {
            draft.extra = Some(extra.clone());
        }
        Ok(())
    }

    fn begin_call(&mut self, index: Option<u64>) -> Result<&mut Draft> {
        ensure!(self.calls.len() < MAX_CALLS, tr("模型请求的步骤格式无效"));
        self.calls.push(Draft {
            index,
            ..Draft::default()
        });
        self.calls.last_mut().context(tr("模型请求的步骤格式无效"))
    }

    fn anthropic_event(&mut self, value: &Value) -> Result<Piece> {
        let index = value.get("index").and_then(Value::as_u64);
        let mut text = None;
        match (value.get("type").and_then(Value::as_str), index) {
            (Some("content_block_start"), Some(index)) => {
                if let Some(block) = value.get("content_block") {
                    self.begin_block(index, block)?;
                }
                // Text blocks follow each other without a separator.
                if index > 0 && text_at(value, "/content_block/type").as_deref() == Some("text") {
                    let start = text_at(value, "/content_block/text").unwrap_or_default();
                    text = Some(format!("\n{start}"));
                }
            }
            (Some("content_block_delta"), Some(index)) => {
                text = text_at(value, "/delta/text");
                self.extend_block(index, value.get("delta").unwrap_or(&Value::Null))?;
            }
            _ => {}
        }
        Ok(Piece {
            text,
            thought: text_at(value, "/delta/thinking"),
            finish: text_at(value, "/delta/stop_reason")
                .map(|reason| self.anthropic_finish(&reason)),
            // The first event counts the input, the last one the output.
            usage: value
                .pointer("/message/usage")
                .or_else(|| value.get("usage"))
                .map(anthropic_usage)
                .unwrap_or_default(),
        })
    }

    fn begin_block(&mut self, index: u64, block: &Value) -> Result<()> {
        self.keep(block.to_string().len())?;
        if text_at(block, "/type").as_deref() == Some("tool_use") {
            let input = block
                .get("input")
                .filter(|input| input.as_object().is_some_and(|input| !input.is_empty()))
                .map(Value::to_string);
            let draft = self.begin_call(Some(index))?;
            draft.id = text_at(block, "/id").unwrap_or_default();
            draft.name = text_at(block, "/name").unwrap_or_default();
            draft.arguments = input.unwrap_or_default();
        }
        self.blocks.push((index, block.clone()));
        Ok(())
    }

    fn extend_block(&mut self, index: u64, delta: &Value) -> Result<()> {
        for field in ["text", "thinking", "signature", "partial_json"] {
            let Some(piece) = delta.get(field).and_then(Value::as_str) else {
                continue;
            };
            self.keep(piece.len())?;
            if field == "partial_json" {
                if let Some(call) = self.calls.iter_mut().find(|c| c.index == Some(index)) {
                    call.arguments.push_str(piece);
                }
            } else if let Some(block) = self
                .blocks
                .iter_mut()
                .find(|(number, _)| *number == index)
                .and_then(|(_, block)| block.as_object_mut())
            {
                match block.get_mut(field) {
                    Some(Value::String(text)) => text.push_str(piece),
                    _ => {
                        block.insert(field.into(), json!(piece));
                    }
                }
            }
        }
        Ok(())
    }

    fn chat_finish(&self, value: &Value) -> Option<Finish> {
        Some(match text_at(value, "/choices/0/finish_reason")?.as_str() {
            "stop" => Finish::Complete,
            "tool_calls" | "function_call" if self.has_calls() => Finish::Complete,
            "length" => Finish::Limit,
            "content_filter" => Finish::Refused,
            _ => unknown_finish(),
        })
    }

    fn anthropic_finish(&self, reason: &str) -> Finish {
        match reason {
            "end_turn" | "stop_sequence" => Finish::Complete,
            "tool_use" if self.has_calls() => Finish::Complete,
            "max_tokens" | "model_context_window_exceeded" => Finish::Limit,
            "refusal" => Finish::Refused,
            _ => unknown_finish(),
        }
    }
}

impl From<&Draft> for Call {
    fn from(draft: &Draft) -> Self {
        Self {
            id: draft.id.clone(),
            name: draft.name.clone(),
            arguments: draft.arguments.clone(),
        }
    }
}

impl From<Draft> for Call {
    fn from(draft: Draft) -> Self {
        Self {
            id: draft.id,
            name: draft.name,
            arguments: draft.arguments,
        }
    }
}

impl Call {
    /// The arguments, or `None` if the model did not write an object.
    pub fn object(&self) -> Option<Map<String, Value>> {
        if self.arguments.trim().is_empty() {
            return Some(Map::new());
        }
        serde_json::from_str(&self.arguments).ok()
    }

    /// The arguments as they are sent back. Services refuse the whole request if they are broken.
    pub fn sent_arguments(&self) -> &str {
        match self.object() {
            Some(object) if !object.is_empty() => &self.arguments,
            _ => "{}",
        }
    }
}

fn chat_usage(value: &Value) -> Usage {
    let count = |name: &str| value.get("usage")?.get(name)?.as_u64();
    Usage {
        input: count("prompt_tokens"),
        output: count("completion_tokens"),
    }
}

/// Text that comes from the cache of the service is counted apart, but it was sent too.
fn anthropic_usage(usage: &Value) -> Usage {
    let count = |name: &str| usage.get(name).and_then(Value::as_u64);
    let cached = ["cache_read_input_tokens", "cache_creation_input_tokens"]
        .iter()
        .filter_map(|name| count(name))
        .fold(0_u64, u64::saturating_add);
    Usage {
        input: count("input_tokens").map(|input| input.saturating_add(cached)),
        output: count("output_tokens"),
    }
}

fn text_at(value: &Value, pointer: &str) -> Option<String> {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn unknown_finish() -> Finish {
    Finish::Interrupted(tr("服务没有说明结束原因").to_owned())
}

/// Fails if the service reports an error inside a successful response. Only the kind of error is
/// used, because the message can repeat the request.
fn check_error(value: &Value) -> Result<()> {
    let Some(error) = value.get("error").filter(|error| !error.is_null()) else {
        return Ok(());
    };
    bail!(match error.get("type").and_then(Value::as_str) {
        Some("overloaded_error") => tr("AI 服务繁忙，请稍后重试"),
        Some("rate_limit_error") => tr("请求过多或额度不足，请稍后重试"),
        _ => tr("AI 服务报告了错误"),
    })
}

#[cfg(test)]
mod tests;
