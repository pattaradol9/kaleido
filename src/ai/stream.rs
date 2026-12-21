//! The streaming harness for the chat agent: one agent turn read as server-sent events, with
//! text, reasoning and tool-call argument fragments forwarded to the UI as they arrive instead
//! of only after the whole reply. The streaming event model and assembler patterns derived from
//! zai-org/ZCode (Apache-2.0).
//!
//! The non-streaming fallback stays in [`super::agent_turn`]; both paths build their requests
//! from the same message builders, so a provider cannot drift between the two.

use std::collections::HashMap;
use std::io::BufRead;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;

use anyhow::Context;
use serde_json::{Value, json};

use super::{
    AGENT_MAX_TOKENS, AGENT_TIMEOUT, Api, ChatTurn, ERROR_BODY_LIMIT, Provider, RETRY_ATTEMPTS, RETRY_BACKOFF,
    ToolCall, ToolDef, anthropic_messages, anthropic_tools, bounded_body, error_message, openai_messages, openai_tools,
    parse_arguments, provider_error, transient, transient_status,
};

/// Total body budget for one streamed reply. `timeout_recv_body` is not restarted per read, so
/// this has to cover the whole token stream of a turn; it sits far above `AGENT_TIMEOUT`
/// because slow providers legitimately stream for many minutes, and it stays finite so a
/// silently stalled stream still ends instead of blocking a read forever.
const STREAM_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30 * 60);

/// Token accounting for one turn, in wire-neutral terms. Cache and reasoning tokens stay
/// separate because providers report them distinctly and the UI shows the breakdown.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub input_tokens: u32,
    pub output_tokens: u32,
    pub cache_read_tokens: u32,
    pub cache_write_tokens: u32,
    pub reasoning_tokens: u32,
}

/// One piece of a streamed turn, pushed to the UI as soon as it is read. The `ToolInput*`
/// variants mirror the argument fragments as they arrive; the committed [`ToolCall`] event
/// follows once a call is complete, so the UI never has to assemble arguments itself.
#[derive(Debug, Clone, PartialEq)]
pub enum StreamEvent {
    TextDelta {
        delta: String,
    },
    ReasoningDelta {
        delta: String,
    },
    ToolInputStart {
        id: String,
        name: String,
    },
    ToolInputDelta {
        id: String,
        delta: String,
    },
    ToolInputEnd {
        id: String,
    },
    /// A complete call, committed at most once per id even if the provider re-delivers it.
    ToolCall(ToolCall),
    /// Emitted once at the natural end of a stream; never after a cancel or a failure.
    Finish {
        usage: Option<Usage>,
        stop_reason: Option<String>,
    },
    /// The provider itself reported an error mid-stream, after partial output may have shown.
    Error(String),
}

/// What one streamed turn added to the conversation: the fragments folded together, ready to
/// feed back into [`super::ChatTurn`] history like a non-streaming [`super::TurnOutput`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StreamedTurn {
    pub text: String,
    pub reasoning: String,
    pub calls: Vec<ToolCall>,
    pub usage: Option<Usage>,
    pub stop_reason: Option<String>,
    /// True when the cooperative cancel flag ended the stream mid-turn. The partial text,
    /// reasoning and any committed calls are kept, matching ZCode's cancelled-stream behavior
    /// of persisting the blocks it already has.
    pub cancelled: bool,
}

/// Stream one agent turn, trying another connection only before any output reaches the UI.
pub async fn agent_turn_stream(
    connections: Vec<super::Connection>,
    system: String,
    turns: Vec<ChatTurn>,
    tools: Vec<ToolDef>,
    events: Sender<StreamEvent>,
    cancel: Arc<AtomicBool>,
) -> anyhow::Result<StreamedTurn> {
    let input = Arc::new((system, turns, tools));
    super::with_failover(connections, |connection, key| {
        let input = input.clone();
        let events = events.clone();
        let cancel = cancel.clone();
        async move {
            tokio::task::spawn_blocking(move || {
                if cancel.load(Ordering::Relaxed) {
                    return Ok(StreamedTurn {
                        cancelled: true,
                        ..Default::default()
                    });
                }
                let model = connection.chat_model().to_owned();
                let mut published = false;
                let mut send = |event| {
                    // The task result delivers provider errors after the retry decision.
                    if matches!(event, StreamEvent::Error(_)) {
                        return Ok(());
                    }
                    published = true;
                    events.send(event)
                };
                let result = agent_turn_stream_sync(
                    connection.provider,
                    connection.endpoint,
                    model,
                    key,
                    &input.0,
                    &input.1,
                    &input.2,
                    &mut send,
                    &cancel,
                );
                if published || cancel.load(Ordering::Relaxed) {
                    return result.map_err(|error| super::StopFailover(error).into());
                }
                result
            })
            .await
            .context("AI agent task failed")?
        }
    })
    .await
}

trait EventSink {
    fn send_event(&mut self, event: StreamEvent) -> Result<(), std::sync::mpsc::SendError<StreamEvent>>;
}

impl<F> EventSink for F
where
    F: FnMut(StreamEvent) -> Result<(), std::sync::mpsc::SendError<StreamEvent>>,
{
    fn send_event(&mut self, event: StreamEvent) -> Result<(), std::sync::mpsc::SendError<StreamEvent>> {
        self(event)
    }
}

/// The blocking body of [`agent_turn_stream`]: one request, one SSE body, read to its end.
// Same parameter set as the async wrapper above, for the same mirror-the-fallback reason.
#[allow(clippy::too_many_arguments)]
fn agent_turn_stream_sync(
    provider: Provider,
    endpoint: String,
    model: String,
    key: String,
    system: &str,
    turns: &[ChatTurn],
    tools: &[ToolDef],
    events: &mut impl EventSink,
    cancel: &AtomicBool,
) -> anyhow::Result<StreamedTurn> {
    let endpoint = endpoint.trim().trim_end_matches('/');
    let (url, request_body) = stream_request(provider, endpoint, &model, system, turns, tools);
    let api = provider.api();
    let mut attempt = 0;
    let mut response = loop {
        // Retries only cover getting the stream started: the first frame may already be on the
        // user's screen, so a later failure must not replay the turn from scratch.
        let sent = {
            let mut request = super::http_agent().post(&url);
            request = match api {
                Api::OpenAiCompatible => request.header("Authorization", &format!("Bearer {key}")),
                Api::Anthropic => request
                    .header("x-api-key", &key)
                    .header("anthropic-version", "2023-06-01"),
                Api::Gemini => request.header("x-goog-api-key", &key),
            };
            request
                .config()
                // ureq 3.4.2 checks the `timeout_per_call` deadline on every phase of the call,
                // including each body read, so that single budget would kill any streamed reply
                // running longer than 180s wall-clock — mid-stream, with partial output already
                // on the screen. The phases up to the response headers each keep a 180s deadline
                // so a hung provider or connection still surfaces; the token stream instead gets
                // the much larger `STREAM_TIMEOUT`, because a `None` body budget would let a
                // silently stalled stream block `read_line` forever and the cooperative `cancel`
                // flag is only checked between lines, so it could not break such a blocked read.
                .timeout_resolve(Some(AGENT_TIMEOUT))
                .timeout_connect(Some(AGENT_TIMEOUT))
                .timeout_send_request(Some(AGENT_TIMEOUT))
                .timeout_send_body(Some(AGENT_TIMEOUT))
                .timeout_recv_response(Some(AGENT_TIMEOUT))
                .timeout_recv_body(Some(STREAM_TIMEOUT))
                // A rejected request carries the provider's reason in its body; it is read below
                // instead of letting the client reduce it to a bare status code.
                .http_status_as_error(false)
                .build()
                .send_json(&request_body)
        };
        let (error, retry) = match sent {
            Ok(response) if response.status().is_success() => break response,
            Ok(mut response) => {
                let status = response.status().as_u16();
                let reason = response
                    .body_mut()
                    .with_config()
                    .limit(ERROR_BODY_LIMIT)
                    .read_to_string()
                    .unwrap_or_default();
                (
                    anyhow::anyhow!(provider_error(status, &reason)).context("stream agent turn from AI provider"),
                    transient_status(status),
                )
            }
            Err(error) => {
                let retry = transient(&error);
                (
                    anyhow::Error::new(error).context("stream agent turn from AI provider"),
                    retry,
                )
            }
        };
        attempt += 1;
        if attempt >= RETRY_ATTEMPTS || !retry {
            return Err(error);
        }
        std::thread::sleep(RETRY_BACKOFF * attempt);
    };

    let mut state = StreamState::default();
    let mut turn = StreamedTurn::default();
    let mut stream_error: Option<String> = None;
    let mut cancelled = false;
    // SSE frames accumulate `data:` lines between blank lines; cap both per-line and per-frame
    // sizes so a misbehaving endpoint cannot exhaust memory.
    const MAX_SSE_LINE_BYTES: usize = 2 * 1024 * 1024;
    const MAX_SSE_FRAME_BYTES: usize = 4 * 1024 * 1024;
    let mut frame = String::new();
    let mut line_buf = Vec::new();
    let mut reader = std::io::BufReader::new(response.body_mut().as_reader());
    loop {
        // The cancel flag is cooperative and checked before every line, so an in-flight frame
        // still lands; the partial turn is kept instead of being thrown away.
        if cancel.load(Ordering::Relaxed) {
            cancelled = true;
            break;
        }
        line_buf.clear();
        let read = std::io::Read::take(&mut reader, (MAX_SSE_LINE_BYTES + 1) as u64).read_until(b'\n', &mut line_buf);
        match read {
            Ok(0) => break,
            Ok(_) => {}
            // Past the first frame a transport failure must not be retried — the UI already
            // showed the partial text — so the turn simply ends here.
            Err(error) => return Err(anyhow::Error::new(error).context("read AI provider stream")),
        }
        anyhow::ensure!(
            line_buf.len() <= MAX_SSE_LINE_BYTES,
            "AI provider stream line exceeds size limit"
        );
        let line = std::str::from_utf8(&line_buf)
            .context("AI provider stream sent invalid UTF-8")?
            .trim_end_matches(['\n', '\r']);
        if line.is_empty() {
            // A blank line closes the frame; empty frames (leading blank lines, comments) carry
            // nothing to parse.
            let payload = std::mem::take(&mut frame);
            if !dispatch(api, &mut state, &mut turn, events, &payload, &mut stream_error)? {
                break;
            }
            continue;
        }
        // `event:` lines are ignored on purpose: every provider's payload JSON carries its own
        // type field, and that is the only one the parsers below trust.
        if let Some(data) = line.strip_prefix("data:") {
            let trimmed = data.trim_start_matches(' ');
            anyhow::ensure!(
                frame.len().saturating_add(trimmed.len()).saturating_add(1) <= MAX_SSE_FRAME_BYTES,
                "AI provider stream event exceeds size limit"
            );
            if !frame.is_empty() {
                frame.push('\n');
            }
            frame.push_str(trimmed);
        }
    }
    if cancelled {
        turn.cancelled = true;
        return Ok(turn);
    }
    if let Some(message) = stream_error {
        anyhow::bail!("AI provider returned an error: {message}");
    }
    // A provider may end the body without a trailing blank line; the last frame still counts.
    if !frame.is_empty() {
        let payload = std::mem::take(&mut frame);
        dispatch(api, &mut state, &mut turn, events, &payload, &mut stream_error)?;
        if let Some(message) = stream_error {
            anyhow::bail!("AI provider returned an error: {message}");
        }
    }
    commit_open_calls(&mut state, &mut turn, events)?;
    anyhow::ensure!(
        !turn.text.trim().is_empty() || !turn.reasoning.trim().is_empty() || !turn.calls.is_empty(),
        "the AI provider stream returned no reply"
    );
    emit(
        events,
        &mut turn,
        StreamEvent::Finish {
            usage: state.usage,
            stop_reason: state.stop_reason.clone(),
        },
    )?;
    Ok(turn)
}

/// Builds the streaming request per provider: the same message builders and token budget as the
/// non-streaming turn, plus each provider's SSE switch.
fn stream_request(
    provider: Provider,
    endpoint: &str,
    model: &str,
    system: &str,
    turns: &[ChatTurn],
    tools: &[ToolDef],
) -> (String, Value) {
    match provider.api() {
        Api::OpenAiCompatible => {
            let mut body = json!({
                "model": model,
                "messages": openai_messages(system, turns),
                "max_tokens": AGENT_MAX_TOKENS,
                "stream": true,
                // Without this switch OpenAI never reports usage on a streamed reply.
                "stream_options": {"include_usage": true},
            });
            if !tools.is_empty() {
                body["tools"] = json!(openai_tools(tools));
            }
            (format!("{endpoint}/chat/completions"), body)
        }
        Api::Anthropic => {
            let mut body = json!({
                "model": model,
                "max_tokens": AGENT_MAX_TOKENS,
                "system": system,
                "messages": anthropic_messages(turns),
                "stream": true,
            });
            if !tools.is_empty() {
                body["tools"] = json!(anthropic_tools(tools));
            }
            (format!("{}/v1/messages", endpoint.trim_end_matches("/v1")), body)
        }
        Api::Gemini => {
            let mut body = json!({
                "contents": gemini_contents(turns),
                "systemInstruction": {"parts":[{"text": system}]},
                "generationConfig": {"maxOutputTokens": AGENT_MAX_TOKENS},
            });
            if !tools.is_empty() {
                body["tools"] = json!([{"functionDeclarations": gemini_declarations(tools)}]);
            }
            // Streaming rides the `streamGenerateContent` surface while the non-streaming turn
            // calls `/interactions`, so the Streaming preference deliberately switches Gemini's
            // API surface and not just the transport of one identical request.
            // `alt=sse` delivers the answer as server-sent events instead of one JSON array.
            (format!("{endpoint}/models/{model}:streamGenerateContent?alt=sse"), body)
        }
    }
}

/// Gemini streaming history: the same turns [`super::gemini_input`] maps for the Interactions
/// API, in the `contents` shape `streamGenerateContent` takes.
fn gemini_contents(turns: &[ChatTurn]) -> Vec<Value> {
    let mut contents = Vec::new();
    for turn in turns {
        match turn {
            ChatTurn::User { text, images } => {
                let mut parts: Vec<Value> = images
                    .iter()
                    .map(|image| json!({"inlineData":{"mimeType":image.media_type,"data":image.data}}))
                    .collect();
                if !text.trim().is_empty() || images.is_empty() {
                    parts.push(json!({"text":text}));
                }
                contents.push(json!({"role":"user","parts":parts}));
            }
            ChatTurn::Assistant { text, tool_calls } => {
                let mut parts = Vec::new();
                if !text.trim().is_empty() {
                    parts.push(json!({"text":text}));
                }
                for call in tool_calls {
                    parts.push(json!({"functionCall":{"name":call.name,"args":call.arguments}}));
                }
                // `generateContent` rejects an empty parts array, the way the Interactions API
                // rejects empty content.
                if parts.is_empty() {
                    parts.push(json!({"text":""}));
                }
                contents.push(json!({"role":"model","parts":parts}));
            }
            ChatTurn::ToolResult { call, ok, body } => {
                let text = if *ok {
                    bounded_body(body)
                } else {
                    format!("ERROR: {}", bounded_body(body))
                };
                contents.push(json!({
                    "role":"user",
                    "parts":[{"functionResponse":{"name":call.name,"response":{"result":text}}}],
                }));
            }
        }
    }
    contents
}

/// The flat function declarations `streamGenerateContent` expects, one per tool.
fn gemini_declarations(tools: &[ToolDef]) -> Vec<Value> {
    tools
        .iter()
        .map(|tool| json!({"name":tool.name,"description":tool.description,"parameters":tool.parameters}))
        .collect()
}

/// What the per-provider frame parsers accumulate across the frames of one stream. The
/// index-to-id maps exist because OpenAI-compatible and Anthropic streams address calls by
/// position while the assembler is keyed by id.
#[derive(Default)]
struct StreamState {
    calls: ToolCallAssembler,
    usage: Option<Usage>,
    stop_reason: Option<String>,
    /// OpenAI-compatible streams address tool calls by `index`; index → assembler id.
    indices: HashMap<u64, String>,
    /// Anthropic streams address content blocks by `index`; tool_use block index → call id.
    blocks: HashMap<u64, String>,
    /// Gemini function calls may arrive without an id; one is synthesized per call in order,
    /// mirroring the `f1`-style ids the non-streaming Gemini path falls back to.
    anonymous: usize,
}

/// Parses one SSE frame payload and forwards its events. Returns false when the stream ends:
/// OpenAI's `[DONE]` sentinel, or a provider error the turn must stop on.
fn dispatch(
    api: Api,
    state: &mut StreamState,
    turn: &mut StreamedTurn,
    events: &mut impl EventSink,
    payload: &str,
    stream_error: &mut Option<String>,
) -> anyhow::Result<bool> {
    let payload = payload.trim();
    if payload.is_empty() {
        return Ok(true);
    }
    if payload == "[DONE]" {
        return Ok(false);
    }
    // Keep-alive junk or a malformed frame is skipped rather than failing a whole turn.
    let Ok(value) = serde_json::from_str::<Value>(payload) else {
        return Ok(true);
    };
    for event in match api {
        Api::OpenAiCompatible => openai_chunk(state, &value),
        Api::Anthropic => anthropic_event(state, &value),
        Api::Gemini => gemini_chunk(state, &value),
    } {
        match event {
            StreamEvent::Error(message) => {
                *stream_error = Some(message.clone());
                // Best effort: the receiver may already be gone, and the error still reaches
                // the caller through the future's Result.
                let _ = events.send_event(StreamEvent::Error(message));
                return Ok(false);
            }
            event => emit(events, turn, event)?,
        }
    }
    Ok(true)
}

/// Forwards one event to the UI and folds it into the returned turn summary. A closed channel
/// means the chat page is gone; the turn stops instead of streaming on for nobody.
fn emit(events: &mut impl EventSink, turn: &mut StreamedTurn, event: StreamEvent) -> anyhow::Result<()> {
    match &event {
        StreamEvent::TextDelta { delta } => turn.text.push_str(delta),
        StreamEvent::ReasoningDelta { delta } => turn.reasoning.push_str(delta),
        StreamEvent::ToolCall(call) => turn.calls.push(call.clone()),
        StreamEvent::Finish { usage, stop_reason } => {
            turn.usage = *usage;
            turn.stop_reason = stop_reason.clone();
        }
        StreamEvent::ToolInputStart { .. }
        | StreamEvent::ToolInputDelta { .. }
        | StreamEvent::ToolInputEnd { .. }
        | StreamEvent::Error(_) => {}
    }
    events
        .send_event(event)
        .map_err(|_| anyhow::anyhow!("the chat page closed its streaming event channel"))
}

/// Commits every call still open: an end signal for the UI first, then the assembled call. A
/// stream cut by `[DONE]` or by the server may never have said which calls are done.
fn commit_open_calls(
    state: &mut StreamState,
    turn: &mut StreamedTurn,
    events: &mut impl EventSink,
) -> anyhow::Result<()> {
    for id in state.calls.open_ids() {
        emit(events, turn, StreamEvent::ToolInputEnd { id: id.clone() })?;
        if let Some(call) = state.calls.end(&id) {
            emit(events, turn, StreamEvent::ToolCall(call))?;
        }
    }
    Ok(())
}

/// Reads a token count out of a JSON value, clamped to what u32 holds. Providers send counts as
/// numbers or null; null means "not reported" and leaves the field untouched.
fn tokens(value: &Value) -> Option<u32> {
    value.as_u64().map(|count| count.min(u32::MAX as u64) as u32)
}

/// One OpenAI-compatible `chat.completion.chunk` payload: text, reasoning and tool-call
/// argument fragments arrive interleaved, and usage plus the finish reason ride the final
/// chunks.
fn openai_chunk(state: &mut StreamState, value: &Value) -> Vec<StreamEvent> {
    // Some gateways answer 200 with an error object instead of chunk frames.
    if let Some(message) = error_message(value) {
        return vec![StreamEvent::Error(message)];
    }
    let mut events = Vec::new();
    let delta = &value["choices"][0]["delta"];
    if let Some(text) = delta["content"].as_str().filter(|text| !text.is_empty()) {
        events.push(StreamEvent::TextDelta {
            delta: text.to_string(),
        });
    }
    // The DeepSeek- and OpenRouter-style reasoning stream.
    if let Some(text) = delta["reasoning_content"].as_str().filter(|text| !text.is_empty()) {
        events.push(StreamEvent::ReasoningDelta {
            delta: text.to_string(),
        });
    }
    for (position, call) in delta["tool_calls"].as_array().unwrap_or(&Vec::new()).iter().enumerate() {
        let index = call["index"].as_u64().unwrap_or(position as u64);
        let id = match state.indices.get(&index).cloned() {
            Some(id) => id,
            None => {
                // The first fragment per index carries the id and the function name; later
                // fragments of the same call repeat the index only.
                let id = call["id"]
                    .as_str()
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("call-{}", index + 1));
                let name = call["function"]["name"].as_str().unwrap_or_default();
                if state.calls.start(&id, name) {
                    events.push(StreamEvent::ToolInputStart {
                        id: id.clone(),
                        name: name.to_string(),
                    });
                }
                state.indices.insert(index, id.clone());
                id
            }
        };
        if let Some(text) = call["function"]["arguments"].as_str().filter(|text| !text.is_empty()) {
            state.calls.delta(&id, text);
            events.push(StreamEvent::ToolInputDelta {
                id,
                delta: text.to_string(),
            });
        }
    }
    // The usage chunk carries empty `choices`; earlier chunks send `"usage": null`.
    let usage = &value["usage"];
    if usage.is_object() {
        let mut current = state.usage.unwrap_or_default();
        if let Some(count) = tokens(&usage["prompt_tokens"]) {
            current.input_tokens = count;
        }
        if let Some(count) = tokens(&usage["completion_tokens"]) {
            current.output_tokens = count;
        }
        if let Some(count) = tokens(&usage["prompt_tokens_details"]["cached_tokens"]) {
            current.cache_read_tokens = count;
        }
        if let Some(count) = tokens(&usage["completion_tokens_details"]["reasoning_tokens"]) {
            current.reasoning_tokens = count;
        }
        state.usage = Some(current);
    }
    if let Some(reason) = value["choices"][0]["finish_reason"]
        .as_str()
        .filter(|reason| !reason.is_empty())
    {
        state.stop_reason = Some(reason.to_string());
    }
    events
}

/// One Anthropic SSE `data` payload: every frame carries a `type` field that decides how it is
/// read. Text, thinking and tool-argument fragments arrive as block deltas addressed by block
/// index.
fn anthropic_event(state: &mut StreamState, value: &Value) -> Vec<StreamEvent> {
    let mut events = Vec::new();
    match value["type"].as_str().unwrap_or_default() {
        "message_start" => {
            let usage = &value["message"]["usage"];
            let mut current = state.usage.unwrap_or_default();
            if let Some(count) = tokens(&usage["input_tokens"]) {
                current.input_tokens = count;
            }
            if let Some(count) = tokens(&usage["cache_read_input_tokens"]) {
                current.cache_read_tokens = count;
            }
            if let Some(count) = tokens(&usage["cache_creation_input_tokens"]) {
                current.cache_write_tokens = count;
            }
            state.usage = Some(current);
        }
        "content_block_start" => {
            let index = value["index"].as_u64().unwrap_or_default();
            let block = &value["content_block"];
            if block["type"] == "tool_use" {
                let name = block["name"].as_str().unwrap_or_default().to_string();
                let id = block["id"]
                    .as_str()
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("call-{}", index + 1));
                state.blocks.insert(index, id.clone());
                if state.calls.start(&id, &name) {
                    events.push(StreamEvent::ToolInputStart { id, name });
                }
            }
        }
        "content_block_delta" => {
            let index = value["index"].as_u64().unwrap_or_default();
            let delta = &value["delta"];
            match delta["type"].as_str().unwrap_or_default() {
                "text_delta" => {
                    if let Some(text) = delta["text"].as_str().filter(|text| !text.is_empty()) {
                        events.push(StreamEvent::TextDelta {
                            delta: text.to_string(),
                        });
                    }
                }
                "thinking_delta" => {
                    if let Some(text) = delta["thinking"].as_str().filter(|text| !text.is_empty()) {
                        events.push(StreamEvent::ReasoningDelta {
                            delta: text.to_string(),
                        });
                    }
                }
                // Thinking signatures and other delta kinds carry nothing the UI shows.
                "input_json_delta" => {
                    if let Some(id) = state.blocks.get(&index).cloned()
                        && let Some(text) = delta["partial_json"].as_str().filter(|text| !text.is_empty())
                    {
                        state.calls.delta(&id, text);
                        events.push(StreamEvent::ToolInputDelta {
                            id,
                            delta: text.to_string(),
                        });
                    }
                }
                _ => {}
            }
        }
        "content_block_stop" => {
            let index = value["index"].as_u64().unwrap_or_default();
            // Only tool_use blocks are in the map, so a hit both closes the fragment stream and
            // commits the call.
            if let Some(id) = state.blocks.remove(&index) {
                events.push(StreamEvent::ToolInputEnd { id: id.clone() });
                if let Some(call) = state.calls.end(&id) {
                    events.push(StreamEvent::ToolCall(call));
                }
            }
        }
        "message_delta" => {
            if let Some(reason) = value["delta"]["stop_reason"]
                .as_str()
                .filter(|reason| !reason.is_empty())
            {
                state.stop_reason = Some(reason.to_string());
            }
            let mut current = state.usage.unwrap_or_default();
            if let Some(count) = tokens(&value["usage"]["output_tokens"]) {
                current.output_tokens = count;
            }
            state.usage = Some(current);
        }
        "message_stop" => {
            // The driver loop emits Finish once the SSE body has ended.
        }
        "error" => {
            if let Some(message) = error_message(value) {
                events.push(StreamEvent::Error(message));
            }
        }
        _ => {}
    }
    events
}

/// One Gemini `streamGenerateContent` chunk: text and reasoning ride content parts, and a
/// finished function call arrives complete in a single `functionCall` part.
fn gemini_chunk(state: &mut StreamState, value: &Value) -> Vec<StreamEvent> {
    if let Some(message) = error_message(value) {
        return vec![StreamEvent::Error(message)];
    }
    let mut events = Vec::new();
    let candidate = &value["candidates"][0];
    for part in candidate["content"]["parts"].as_array().unwrap_or(&Vec::new()) {
        let call = &part["functionCall"];
        if let Some(name) = call["name"].as_str().filter(|name| !name.is_empty()) {
            let id = call["id"]
                .as_str()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    state.anonymous += 1;
                    format!("f{}", state.anonymous)
                });
            if state.calls.start(&id, name) {
                events.push(StreamEvent::ToolInputStart {
                    id: id.clone(),
                    name: name.to_string(),
                });
            }
            // Gemini hands over the whole argument object at once, so the call commits
            // immediately instead of waiting for fragments.
            let raw = if call["arguments"].is_null() {
                &call["args"]
            } else {
                &call["arguments"]
            };
            if let Some(call) = state.calls.commit_final(&id, name, parse_arguments(raw.clone())) {
                events.push(StreamEvent::ToolCall(call));
            }
        } else if let Some(text) = part["text"].as_str().filter(|text| !text.is_empty()) {
            // A part with `"thought": true` streams the model's private reasoning.
            if part["thought"] == true {
                events.push(StreamEvent::ReasoningDelta {
                    delta: text.to_string(),
                });
            } else {
                events.push(StreamEvent::TextDelta {
                    delta: text.to_string(),
                });
            }
        }
    }
    if let Some(reason) = candidate["finishReason"].as_str().filter(|reason| !reason.is_empty()) {
        state.stop_reason = Some(reason.to_string());
    }
    let usage = &value["usageMetadata"];
    if usage.is_object() {
        let mut current = state.usage.unwrap_or_default();
        if let Some(count) = tokens(&usage["promptTokenCount"]) {
            current.input_tokens = count;
        }
        if let Some(count) = tokens(&usage["candidatesTokenCount"]) {
            current.output_tokens = count;
        }
        if let Some(count) = tokens(&usage["thoughtsTokenCount"]) {
            current.reasoning_tokens = count;
        }
        state.usage = Some(current);
    }
    events
}

/// Assembles streamed tool-call fragments into complete calls. Providers deliver a call either
/// as argument fragments keyed by id (OpenAI-compatible, Anthropic) or as one complete call
/// (Gemini), and a call may also be re-delivered after it was committed. The assembler keeps
/// insertion order, joins the fragments per id and applies the end-gate rule derived from
/// zai-org/ZCode: an id is never handed out twice.
#[derive(Debug, Default)]
pub struct ToolCallAssembler {
    calls: Vec<CallInProgress>,
}

#[derive(Debug)]
struct CallInProgress {
    id: String,
    name: String,
    args: String,
    committed: bool,
}

impl ToolCallAssembler {
    fn entry(&mut self, id: &str) -> Option<&mut CallInProgress> {
        self.calls.iter_mut().find(|call| call.id == id)
    }

    /// Begins a call. Returns false when the id was already seen, so the caller emits
    /// `ToolInputStart` only once per call.
    pub fn start(&mut self, id: &str, name: &str) -> bool {
        if self.entry(id).is_some() {
            return false;
        }
        self.calls.push(CallInProgress {
            id: id.to_string(),
            name: name.to_string(),
            args: String::new(),
            committed: false,
        });
        true
    }

    /// Appends an argument fragment to the call with this id; unknown ids are ignored, since a
    /// fragment without a started call has nowhere to belong.
    pub fn delta(&mut self, id: &str, text: &str) {
        if let Some(call) = self.entry(id) {
            call.args.push_str(text);
        }
    }

    /// Finishes the call with this id, parsing its accumulated argument fragments. Returns
    /// `None` for unknown ids and for ids already handed out (the end-gate rule).
    pub fn end(&mut self, id: &str) -> Option<ToolCall> {
        let call = self.entry(id)?;
        if call.committed {
            return None;
        }
        call.committed = true;
        Some(ToolCall {
            id: call.id.clone(),
            name: call.name.clone(),
            // Unparseable or empty fragments become an empty object, so the executor reports
            // the missing arguments instead of the turn failing (same rule as
            // [`super::parse_arguments`]).
            arguments: parse_arguments(Value::String(std::mem::take(&mut call.args))),
        })
    }

    /// Commits a call that arrived complete in one piece, dropping re-deliveries of an id that
    /// was already handed out.
    pub fn commit_final(&mut self, id: &str, name: &str, arguments: Value) -> Option<ToolCall> {
        if self.entry(id).is_some_and(|call| call.committed) {
            return None;
        }
        if self.entry(id).is_none() {
            self.calls.push(CallInProgress {
                id: id.to_string(),
                name: String::new(),
                args: String::new(),
                committed: false,
            });
        }
        let call = self.entry(id)?;
        call.name = name.to_string();
        call.committed = true;
        Some(ToolCall {
            id: call.id.clone(),
            name: call.name.clone(),
            arguments,
        })
    }

    /// Ids of calls that have started but not been handed out yet, in arrival order.
    pub fn open_ids(&self) -> Vec<String> {
        self.calls
            .iter()
            .filter(|call| !call.committed)
            .map(|call| call.id.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::Risk;
    use std::sync::mpsc;

    /// Runs whole SSE payloads through [`dispatch`] the way the driver does, then mirrors the
    /// driver's end-of-stream handling (commit open calls, emit Finish — unless a provider
    /// error ended the stream first). `Value::Null` payloads stand in for OpenAI's bare
    /// `data: [DONE]` sentinel. Returns the state, the assembled turn and every event the
    /// receiver collected.
    fn run(api: Api, payloads: &[Value]) -> (StreamState, StreamedTurn, Vec<StreamEvent>, Option<String>) {
        let (sender, receiver) = mpsc::channel();
        let mut state = StreamState::default();
        let mut turn = StreamedTurn::default();
        let mut stream_error = None;
        for payload in payloads {
            let wire = if payload.is_null() {
                "[DONE]".to_string()
            } else {
                payload.to_string()
            };
            dispatch(
                api,
                &mut state,
                &mut turn,
                &mut |event| sender.send(event),
                &wire,
                &mut stream_error,
            )
            .unwrap();
        }
        if stream_error.is_none() {
            commit_open_calls(&mut state, &mut turn, &mut |event| sender.send(event)).unwrap();
            emit(
                &mut |event| sender.send(event),
                &mut turn,
                StreamEvent::Finish {
                    usage: state.usage,
                    stop_reason: state.stop_reason.clone(),
                },
            )
            .unwrap();
        }
        drop(sender);
        (state, turn, receiver.try_iter().collect(), stream_error)
    }

    #[test]
    fn openai_stream_assembles_text_reasoning_and_a_tool_call() {
        let (_, turn, events, error) = run(
            Api::OpenAiCompatible,
            &[
                json!({"choices":[{"delta":{"content":"Let me "}}]}),
                json!({"choices":[{"delta":{"reasoning_content":"checking pods"}}]}),
                json!({"choices":[{"delta":{"content":"look."}}]}),
                json!({"choices":[{"delta":{"tool_calls":[
                    {"index":0,"id":"call_1","type":"function","function":{"name":"get_pod_logs","arguments":"{\"name\":"}},
                ]}}]}),
                json!({"choices":[{"delta":{"tool_calls":[
                    {"index":0,"function":{"arguments":"\"checkout\"}"}},
                ]}}]}),
                json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]}),
                json!({"choices":[],"usage":{"prompt_tokens":25,"completion_tokens":9,"prompt_tokens_details":{"cached_tokens":7},"completion_tokens_details":{"reasoning_tokens":4}}}),
                Value::Null,
            ],
        );
        assert!(error.is_none());
        assert_eq!(
            events,
            vec![
                StreamEvent::TextDelta {
                    delta: "Let me ".into()
                },
                StreamEvent::ReasoningDelta {
                    delta: "checking pods".into()
                },
                StreamEvent::TextDelta { delta: "look.".into() },
                StreamEvent::ToolInputStart {
                    id: "call_1".into(),
                    name: "get_pod_logs".into()
                },
                StreamEvent::ToolInputDelta {
                    id: "call_1".into(),
                    delta: "{\"name\":".into()
                },
                StreamEvent::ToolInputDelta {
                    id: "call_1".into(),
                    delta: "\"checkout\"}".into()
                },
                StreamEvent::ToolInputEnd { id: "call_1".into() },
                StreamEvent::ToolCall(ToolCall {
                    id: "call_1".into(),
                    name: "get_pod_logs".into(),
                    arguments: json!({"name":"checkout"}),
                }),
                StreamEvent::Finish {
                    usage: Some(Usage {
                        input_tokens: 25,
                        output_tokens: 9,
                        cache_read_tokens: 7,
                        cache_write_tokens: 0,
                        reasoning_tokens: 4,
                    }),
                    stop_reason: Some("tool_calls".into()),
                },
            ]
        );
        assert_eq!(turn.text, "Let me look.");
        assert_eq!(turn.reasoning, "checking pods");
        assert_eq!(turn.calls.len(), 1);
        assert_eq!(turn.stop_reason.as_deref(), Some("tool_calls"));
        assert!(!turn.cancelled);
    }

    #[test]
    fn an_openai_error_frame_stops_the_stream_after_the_partial_output() {
        let (state, turn, events, error) = run(
            Api::OpenAiCompatible,
            &[
                json!({"choices":[{"delta":{"content":"partial"}}]}),
                json!({"error":{"message":"model overloaded","type":"server_error"}}),
            ],
        );
        assert_eq!(error.as_deref(), Some("model overloaded"));
        assert_eq!(
            events,
            vec![
                StreamEvent::TextDelta {
                    delta: "partial".into()
                },
                StreamEvent::Error("model overloaded".into()),
            ]
        );
        // The turn keeps what was already shown, and no Finish is emitted after an error.
        assert_eq!(turn.text, "partial");
        assert!(state.calls.open_ids().is_empty());
    }

    #[test]
    fn anthropic_frames_assemble_text_thinking_and_tool_arguments() {
        let (_, turn, events, error) = run(
            Api::Anthropic,
            &[
                json!({"type":"message_start","message":{"usage":{"input_tokens":25,"cache_read_input_tokens":10,"cache_creation_input_tokens":5}}}),
                json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
                json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Scaling "}}),
                json!({"type":"content_block_start","index":1,"content_block":{"type":"thinking","thinking":""}}),
                json!({"type":"content_block_delta","index":1,"delta":{"type":"thinking_delta","thinking":"checking replicas"}}),
                json!({"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"toolu_1","name":"scale"}}),
                json!({"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"{\"replicas\""}}),
                json!({"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":":2}"}}),
                json!({"type":"content_block_stop","index":2}),
                json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":100}}),
                json!({"type":"message_stop"}),
            ],
        );
        assert!(error.is_none());
        assert_eq!(
            events,
            vec![
                StreamEvent::TextDelta {
                    delta: "Scaling ".into()
                },
                StreamEvent::ReasoningDelta {
                    delta: "checking replicas".into()
                },
                StreamEvent::ToolInputStart {
                    id: "toolu_1".into(),
                    name: "scale".into()
                },
                StreamEvent::ToolInputDelta {
                    id: "toolu_1".into(),
                    delta: "{\"replicas\"".into()
                },
                StreamEvent::ToolInputDelta {
                    id: "toolu_1".into(),
                    delta: ":2}".into()
                },
                StreamEvent::ToolInputEnd { id: "toolu_1".into() },
                StreamEvent::ToolCall(ToolCall {
                    id: "toolu_1".into(),
                    name: "scale".into(),
                    arguments: json!({"replicas":2}),
                }),
                StreamEvent::Finish {
                    usage: Some(Usage {
                        input_tokens: 25,
                        output_tokens: 100,
                        cache_read_tokens: 10,
                        cache_write_tokens: 5,
                        reasoning_tokens: 0,
                    }),
                    stop_reason: Some("tool_use".into()),
                },
            ]
        );
        assert_eq!(turn.text, "Scaling ");
        assert_eq!(turn.reasoning, "checking replicas");
    }

    #[test]
    fn an_anthropic_error_frame_reports_the_providers_message() {
        let (state, _, events, error) = run(
            Api::Anthropic,
            &[
                json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_1","name":"scale"}}),
                json!({"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}),
            ],
        );
        assert_eq!(error.as_deref(), Some("Overloaded"));
        assert_eq!(events.last(), Some(&StreamEvent::Error("Overloaded".into())));
        // The open tool call was never committed; the driver drops it with the failed turn.
        assert_eq!(state.calls.open_ids(), vec!["toolu_1".to_string()]);
    }

    #[test]
    fn gemini_chunks_commit_function_calls_immediately() {
        let (_, turn, events, error) = run(
            Api::Gemini,
            &[
                json!({"candidates":[{"content":{"parts":[{"text":"Checking "},{"text":"the pod"}],"role":"model"}}]}),
                json!({"candidates":[{"content":{"parts":[{"thought":true,"text":"private reasoning"}]}}]}),
                json!({"candidates":[{"content":{"parts":[{"functionCall":{"name":"get_pod_logs","args":{"name":"checkout"}}}]}}]}),
                json!({"candidates":[{"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":11,"candidatesTokenCount":6,"thoughtsTokenCount":3}}),
            ],
        );
        assert!(error.is_none());
        assert_eq!(
            events,
            vec![
                StreamEvent::TextDelta {
                    delta: "Checking ".into()
                },
                StreamEvent::TextDelta {
                    delta: "the pod".into()
                },
                StreamEvent::ReasoningDelta {
                    delta: "private reasoning".into()
                },
                StreamEvent::ToolInputStart {
                    id: "f1".into(),
                    name: "get_pod_logs".into()
                },
                StreamEvent::ToolCall(ToolCall {
                    id: "f1".into(),
                    name: "get_pod_logs".into(),
                    arguments: json!({"name":"checkout"}),
                }),
                StreamEvent::Finish {
                    usage: Some(Usage {
                        input_tokens: 11,
                        output_tokens: 6,
                        cache_read_tokens: 0,
                        cache_write_tokens: 0,
                        reasoning_tokens: 3,
                    }),
                    stop_reason: Some("STOP".into()),
                },
            ]
        );
        assert_eq!(turn.text, "Checking the pod");
        assert_eq!(turn.reasoning, "private reasoning");
    }

    #[test]
    fn a_gemini_error_frame_reports_the_providers_message() {
        let (_, _, events, error) = run(Api::Gemini, &[json!({"error":{"code":429,"message":"quota exceeded"}})]);
        assert_eq!(error.as_deref(), Some("quota exceeded"));
        assert_eq!(events, vec![StreamEvent::Error("quota exceeded".into())]);
    }

    #[test]
    fn a_cancelled_stream_keeps_the_partial_text_and_committed_calls_only() {
        let (sender, _receiver) = mpsc::channel();
        let mut state = StreamState::default();
        let mut turn = StreamedTurn::default();
        let mut stream_error = None;
        for payload in [
            json!({"choices":[{"delta":{"content":"partial ans"}}]}),
            json!({"choices":[{"delta":{"tool_calls":[
                {"index":0,"id":"call_1","function":{"name":"scale","arguments":"{\"re"}},
            ]}}]}),
            json!({"choices":[{"delta":{"tool_calls":[
                {"index":1,"id":"call_2","function":{"name":"list","arguments":"{}"}},
            ]},"finish_reason":"tool_calls"}]}),
        ] {
            dispatch(
                Api::OpenAiCompatible,
                &mut state,
                &mut turn,
                &mut |event| sender.send(event),
                &payload.to_string(),
                &mut stream_error,
            )
            .unwrap();
        }
        // The cancel flag ends the loop before the driver commits anything, so the fragments
        // stay uncommitted while the partial text is kept for the transcript.
        assert_eq!(turn.text, "partial ans");
        assert!(turn.calls.is_empty());
        assert_eq!(state.calls.open_ids(), vec!["call_1".to_string(), "call_2".to_string()]);
        // What the driver did commit before the cancel stays on the wire for the UI.
        let call = state.calls.end("call_2").unwrap();
        emit(&mut |event| sender.send(event), &mut turn, StreamEvent::ToolCall(call)).unwrap();
        assert_eq!(turn.calls.len(), 1);
        assert_eq!(turn.calls[0].id, "call_2");
    }

    #[test]
    fn the_openai_done_sentinel_ends_the_stream() {
        let (sender, _receiver) = mpsc::channel();
        let mut state = StreamState::default();
        let mut turn = StreamedTurn::default();
        let mut stream_error = None;
        // Ordinary frames keep the stream going.
        assert!(
            dispatch(
                Api::OpenAiCompatible,
                &mut state,
                &mut turn,
                &mut |event| sender.send(event),
                "{}",
                &mut stream_error
            )
            .unwrap()
        );
        // A malformed frame is skipped rather than ending the turn.
        assert!(
            dispatch(
                Api::OpenAiCompatible,
                &mut state,
                &mut turn,
                &mut |event| sender.send(event),
                "{oops",
                &mut stream_error
            )
            .unwrap()
        );
        assert!(
            !dispatch(
                Api::OpenAiCompatible,
                &mut state,
                &mut turn,
                &mut |event| sender.send(event),
                "[DONE]",
                &mut stream_error
            )
            .unwrap()
        );
    }

    #[test]
    fn the_assembler_never_hands_out_an_id_twice() {
        let mut calls = ToolCallAssembler::default();
        assert!(calls.start("a", "scale"));
        calls.delta("a", "{\"repl");
        calls.delta("a", "icas\":2}");
        assert_eq!(
            calls.end("a"),
            Some(ToolCall {
                id: "a".into(),
                name: "scale".into(),
                arguments: json!({"replicas":2}),
            })
        );
        // The end-gate rule: re-deliveries of a finished id are dropped.
        assert_eq!(calls.end("a"), None);
        assert!(!calls.start("a", "scale"));
        assert_eq!(calls.commit_final("a", "scale", json!({"replicas":3})), None);
        // A final call for a fresh id still lands, in insertion order.
        assert!(calls.start("b", "drain"));
        assert_eq!(
            calls.commit_final("b", "drain", json!({})).map(|call| call.id),
            Some("b".into())
        );
        assert_eq!(
            calls
                .commit_final("c", "delete", json!({"kind":"Pod"}))
                .map(|call| call.id),
            Some("c".into())
        );
        assert!(calls.open_ids().is_empty());
    }

    #[test]
    fn unparseable_argument_fragments_become_an_empty_object() {
        let mut calls = ToolCallAssembler::default();
        assert!(calls.start("a", "scale"));
        assert_eq!(calls.end("a").unwrap().arguments, json!({}));
        assert!(calls.start("b", "scale"));
        calls.delta("b", "{oops");
        assert_eq!(calls.end("b").unwrap().arguments, json!({}));
        // Deltas for unknown ids are ignored instead of failing the turn.
        calls.delta("missing", "{\"x\":1}");
        assert_eq!(calls.end("missing"), None);
    }

    #[test]
    fn stream_requests_carry_each_providers_sse_switch() {
        let turns = Vec::new();
        let tools = Vec::new();
        let (url, body) = stream_request(
            Provider::OpenAi,
            "https://api.openai.com/v1",
            "gpt",
            "be brief",
            &turns,
            &tools,
        );
        assert_eq!(url, "https://api.openai.com/v1/chat/completions");
        assert_eq!(body["stream"], json!(true));
        assert_eq!(body["stream_options"], json!({"include_usage": true}));
        assert_eq!(body["max_tokens"], json!(AGENT_MAX_TOKENS));
        let (url, body) = stream_request(
            Provider::Anthropic,
            "https://api.anthropic.com",
            "claude",
            "be brief",
            &turns,
            &tools,
        );
        assert_eq!(url, "https://api.anthropic.com/v1/messages");
        assert_eq!(body["stream"], json!(true));
        assert_eq!(body["messages"], json!([]));
        let (url, body) = stream_request(
            Provider::Gemini,
            "https://generativelanguage.googleapis.com/v1beta",
            "gemini-3.8-flash",
            "be brief",
            &turns,
            &tools,
        );
        assert_eq!(
            url,
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-3.8-flash:streamGenerateContent?alt=sse"
        );
        assert_eq!(body["contents"], json!([]));
        assert_eq!(body["generationConfig"]["maxOutputTokens"], json!(AGENT_MAX_TOKENS));
        // The tool catalogue rides along in each wire format.
        let tools = vec![ToolDef {
            name: "scale",
            description: "d",
            parameters: json!({"type":"object"}),
            write: true,
            risk: Risk::Low,
            destructive: false,
            concurrent_safe: true,
        }];
        let (_, body) = stream_request(
            Provider::OpenAi,
            "https://api.openai.com/v1",
            "gpt",
            "s",
            &turns,
            &tools,
        );
        assert_eq!(body["tools"][0]["function"]["name"], json!("scale"));
        let (_, body) = stream_request(
            Provider::Anthropic,
            "https://api.anthropic.com",
            "claude",
            "s",
            &turns,
            &tools,
        );
        assert_eq!(body["tools"][0]["name"], json!("scale"));
        let (_, body) = stream_request(
            Provider::Gemini,
            "https://generativelanguage.googleapis.com/v1beta",
            "gemini",
            "s",
            &turns,
            &tools,
        );
        assert_eq!(body["tools"][0]["functionDeclarations"][0]["name"], json!("scale"));
    }

    #[test]
    fn gemini_history_replays_calls_and_results() {
        let turns = vec![
            ChatTurn::User {
                text: "why slow".into(),
                images: Vec::new(),
            },
            ChatTurn::Assistant {
                text: "checking".into(),
                tool_calls: vec![ToolCall {
                    id: "f1".into(),
                    name: "get_pod_logs".into(),
                    arguments: json!({"name":"checkout"}),
                }],
            },
            ChatTurn::ToolResult {
                call: ToolCall {
                    id: "f1".into(),
                    name: "get_pod_logs".into(),
                    arguments: json!({}),
                },
                ok: false,
                body: "forbidden".into(),
            },
        ];
        let contents = gemini_contents(&turns);
        assert_eq!(contents[0], json!({"role":"user","parts":[{"text":"why slow"}]}));
        assert_eq!(
            contents[1],
            json!({"role":"model","parts":[{"text":"checking"},{"functionCall":{"name":"get_pod_logs","args":{"name":"checkout"}}}]})
        );
        let response = &contents[2]["parts"][0]["functionResponse"];
        assert_eq!(response["name"], json!("get_pod_logs"));
        assert_eq!(response["response"]["result"], json!("ERROR: forbidden"));
    }
}
