//! BYOK support for the traffic query helper and the assistant chat agent. The API key lives in
//! the OS credential store; the traffic helper sends only the user's question and capture context,
//! and the chat agent sends its transcript and tool results — captured traffic itself only leaves
//! this computer when the user asks the assistant to query it.

pub mod agent;
pub mod tools;

use anyhow::{Context, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const SERVICE: &str = "dev.kaleido.app";
const LEGACY_USER: &str = "traffic-ai-api-key";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    #[default]
    OpenAi,
    Anthropic,
    Gemini,
    Xai,
    DeepSeek,
    Mistral,
    Groq,
    Cerebras,
    OpenRouter,
    Together,
    Fireworks,
    Perplexity,
    Cohere,
    Nvidia,
    HuggingFace,
    Cloudflare,
    Novita,
    GitHub,
    Custom,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Api {
    OpenAiCompatible,
    Anthropic,
    Gemini,
}

impl Provider {
    pub const ALL: [Self; 19] = [
        Self::OpenAi,
        Self::Anthropic,
        Self::Gemini,
        Self::Xai,
        Self::DeepSeek,
        Self::Mistral,
        Self::Groq,
        Self::Cerebras,
        Self::OpenRouter,
        Self::Together,
        Self::Fireworks,
        Self::Perplexity,
        Self::Cohere,
        Self::Nvidia,
        Self::HuggingFace,
        Self::Cloudflare,
        Self::Novita,
        Self::GitHub,
        Self::Custom,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::OpenAi => "OpenAI",
            Self::Anthropic => "Anthropic",
            Self::Gemini => "Google Gemini",
            Self::Xai => "xAI",
            Self::DeepSeek => "DeepSeek",
            Self::Mistral => "Mistral AI",
            Self::Groq => "Groq",
            Self::Cerebras => "Cerebras",
            Self::OpenRouter => "OpenRouter",
            Self::Together => "Together AI",
            Self::Fireworks => "Fireworks AI",
            Self::Perplexity => "Perplexity",
            Self::Cohere => "Cohere",
            Self::Nvidia => "NVIDIA NIM",
            Self::HuggingFace => "Hugging Face",
            Self::Cloudflare => "Cloudflare Workers AI",
            Self::Novita => "Novita AI",
            Self::GitHub => "GitHub Models",
            Self::Custom => "Custom OpenAI-compatible",
        }
    }

    pub fn endpoint(self) -> &'static str {
        match self {
            Self::OpenAi => "https://api.openai.com/v1",
            Self::Anthropic => "https://api.anthropic.com",
            Self::Gemini => "https://generativelanguage.googleapis.com/v1beta",
            Self::Xai => "https://api.x.ai/v1",
            Self::DeepSeek => "https://api.deepseek.com",
            Self::Mistral => "https://api.mistral.ai/v1",
            Self::Groq => "https://api.groq.com/openai/v1",
            Self::Cerebras => "https://api.cerebras.ai/v1",
            Self::OpenRouter => "https://openrouter.ai/api/v1",
            Self::Together => "https://api.together.xyz/v1",
            Self::Fireworks => "https://api.fireworks.ai/inference/v1",
            Self::Perplexity => "https://api.perplexity.ai",
            Self::Cohere => "https://api.cohere.com/compatibility/v1",
            Self::Nvidia => "https://integrate.api.nvidia.com/v1",
            Self::HuggingFace => "https://router.huggingface.co/v1",
            Self::Cloudflare => "https://api.cloudflare.com/client/v4/accounts/ACCOUNT_ID/ai/v1",
            Self::Novita => "https://api.novita.ai/v3/openai",
            Self::GitHub => "https://models.github.ai/inference",
            Self::Custom => "",
        }
    }

    pub fn model(self) -> &'static str {
        match self {
            Self::OpenAi => "gpt-6-luna",
            Self::Anthropic => "claude-sonnet-5",
            Self::Gemini => "gemini-3.8-flash",
            Self::Xai => "grok-4.7",
            Self::DeepSeek => "deepseek-flash",
            Self::Mistral => "mistral-small-latest",
            Self::Groq => "openai/gpt-oss-120b",
            Self::Cerebras => "gpt-oss-120b",
            Self::OpenRouter => "openai/gpt-6-luna",
            Self::Together => "meta-llama/Llama-3.3-70B-Instruct-Turbo",
            Self::Fireworks => "accounts/fireworks/models/llama-v3p3-70b-instruct",
            Self::Perplexity => "sonar",
            Self::Cohere => "command-a-03-2025",
            Self::Nvidia => "meta/llama-3.3-70b-instruct",
            Self::HuggingFace => "openai/gpt-oss-120b",
            Self::Cloudflare => "@cf/meta/llama-3.3-70b-instruct-fp8-fast",
            Self::Novita => "deepseek/deepseek-v3.1",
            Self::GitHub => "openai/gpt-4.1-mini",
            Self::Custom => "model-name",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
            Self::Xai => "xai",
            Self::DeepSeek => "deepseek",
            Self::Mistral => "mistral",
            Self::Groq => "groq",
            Self::Cerebras => "cerebras",
            Self::OpenRouter => "openrouter",
            Self::Together => "together",
            Self::Fireworks => "fireworks",
            Self::Perplexity => "perplexity",
            Self::Cohere => "cohere",
            Self::Nvidia => "nvidia",
            Self::HuggingFace => "huggingface",
            Self::Cloudflare => "cloudflare",
            Self::Novita => "novita",
            Self::GitHub => "github",
            Self::Custom => "custom",
        }
    }

    pub fn endpoint_hint(self) -> &'static str {
        match self {
            Self::Custom => "Base URL for an OpenAI-compatible API",
            Self::Cloudflare => "Replace ACCOUNT_ID in the endpoint with your Cloudflare account ID",
            _ => "Provider API base URL",
        }
    }

    fn api(self) -> Api {
        match self {
            Self::Anthropic => Api::Anthropic,
            Self::Gemini => Api::Gemini,
            _ => Api::OpenAiCompatible,
        }
    }

    fn key_user(self) -> String {
        format!("traffic-ai-api-key-{}", self.icon())
    }
}

/// Tests the configured credential and loads model IDs from the provider's model catalog.
pub async fn test_connection(provider: Provider, endpoint: String, key: String) -> anyhow::Result<Vec<String>> {
    tokio::task::spawn_blocking(move || test_connection_sync(provider, endpoint, key))
        .await
        .context("connection test task failed")?
}

fn test_connection_sync(provider: Provider, endpoint: String, key: String) -> anyhow::Result<Vec<String>> {
    let endpoint = endpoint.trim().trim_end_matches('/');
    let url = match provider.api() {
        Api::OpenAiCompatible => format!("{endpoint}/models"),
        Api::Anthropic => format!("{}/v1/models?limit=1000", endpoint.trim_end_matches("/v1")),
        Api::Gemini => format!("{endpoint}/models?pageSize=1000"),
    };
    let mut request = ureq::get(url);
    request = match provider.api() {
        Api::OpenAiCompatible => request.header("Authorization", &format!("Bearer {key}")),
        Api::Anthropic => request
            .header("x-api-key", &key)
            .header("anthropic-version", "2023-06-01"),
        Api::Gemini => request.header("x-goog-api-key", &key),
    };
    let response = request
        .call()
        .context("connect to provider and request its model catalog")?;
    let body: Value = response
        .into_body()
        .read_json()
        .context("read provider model catalog")?;
    let entries = body["data"]
        .as_array()
        .or_else(|| body["models"].as_array())
        .context("provider returned no model list")?;
    let mut models = Vec::new();
    for entry in entries {
        let Some(id) = entry["id"].as_str().or_else(|| entry["name"].as_str()) else {
            continue;
        };
        let id = id.trim().trim_start_matches("models/");
        if id.is_empty() {
            continue;
        }
        // Gemini's catalog also contains embedding and media models; this helper needs text chat.
        if provider == Provider::Gemini && !(id.starts_with("gemini-") || id.starts_with("gemma-")) {
            continue;
        }
        if !models.iter().any(|existing| existing == id) {
            models.push(id.to_string());
        }
    }
    ensure!(
        !models.is_empty(),
        "connected, but the provider returned no chat models"
    );
    Ok(models)
}

pub fn read_key(provider: Provider) -> anyhow::Result<Option<String>> {
    let entry = keyring::Entry::new(SERVICE, &provider.key_user()).context("open OS credential store")?;
    match entry.get_password() {
        Ok(key) => Ok(Some(key)),
        Err(keyring::Error::NoEntry) if provider == Provider::OpenAi => {
            let legacy = keyring::Entry::new(SERVICE, LEGACY_USER).context("open legacy OS credential")?;
            match legacy.get_password() {
                Ok(key) => Ok(Some(key)),
                Err(keyring::Error::NoEntry) => Ok(None),
                Err(error) => Err(error).context("read API key from OS credential store"),
            }
        }
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(error) => Err(error).context("read API key from OS credential store"),
    }
}

pub fn save_key(provider: Provider, key: &str) -> anyhow::Result<()> {
    ensure!(!key.trim().is_empty(), "API key cannot be empty");
    keyring::Entry::new(SERVICE, &provider.key_user())
        .context("open OS credential store")?
        .set_password(key.trim())
        .context("save API key to OS credential store")
}

pub fn delete_key(provider: Provider) -> anyhow::Result<()> {
    let entry = keyring::Entry::new(SERVICE, &provider.key_user()).context("open OS credential store")?;
    match entry.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => {}
        Err(error) => return Err(error).context("remove API key from OS credential store"),
    }
    if provider == Provider::OpenAi {
        let legacy = keyring::Entry::new(SERVICE, LEGACY_USER).context("open legacy OS credential")?;
        match legacy.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => {}
            Err(error) => return Err(error).context("remove legacy API key from OS credential store"),
        }
    }
    Ok(())
}

/// Ask a provider to translate a request into a query. `context` says what the current capture
/// holds — the query being refined and the service and namespace names — so the answer can use
/// real names.
pub async fn suggest_query(
    provider: Provider,
    endpoint: String,
    model: String,
    key: String,
    question: String,
    context: String,
) -> anyhow::Result<String> {
    tokio::task::spawn_blocking(move || suggest_query_sync(provider, endpoint, model, key, question, context))
        .await
        .context("AI request task failed")?
}

/// Send a plain chat message using the same provider configuration as the traffic assistant.
pub async fn chat(
    provider: Provider,
    endpoint: String,
    model: String,
    key: String,
    message: String,
) -> anyhow::Result<String> {
    tokio::task::spawn_blocking(move || chat_sync(provider, endpoint, model, key, message))
        .await
        .context("AI chat task failed")?
}

fn chat_sync(
    provider: Provider,
    endpoint: String,
    model: String,
    key: String,
    message: String,
) -> anyhow::Result<String> {
    let endpoint = endpoint.trim().trim_end_matches('/');
    let (url, request_body) = match provider.api() {
        Api::OpenAiCompatible => (
            format!("{endpoint}/chat/completions"),
            json!({
                "model": model,
                "messages": [{"role":"user","content":message}],
                "max_tokens": 1024
            }),
        ),
        Api::Anthropic => (
            format!("{}/v1/messages", endpoint.trim_end_matches("/v1")),
            json!({
                "model": model,
                "max_tokens": 1024,
                "messages": [{"role":"user","content":message}]
            }),
        ),
        Api::Gemini => (
            format!("{endpoint}/interactions"),
            json!({
                "model": model,
                "input": message,
                "generation_config":{"max_output_tokens":1024},
                "store": false
            }),
        ),
    };
    let mut request = ureq::post(url);
    request = match provider.api() {
        Api::OpenAiCompatible => request.header("Authorization", &format!("Bearer {key}")),
        Api::Anthropic => request
            .header("x-api-key", &key)
            .header("anthropic-version", "2023-06-01"),
        Api::Gemini => request.header("x-goog-api-key", &key),
    };
    let response = request
        .send_json(request_body)
        .context("send chat message to AI provider")?;
    let body: Value = response.into_body().read_json().context("read AI provider response")?;
    let answer = match provider.api() {
        Api::OpenAiCompatible => body["choices"][0]["message"]["content"].as_str(),
        Api::Anthropic => body["content"]
            .as_array()
            .and_then(|items| items.iter().find_map(|item| item["text"].as_str())),
        Api::Gemini => body["steps"]
            .as_array()
            .and_then(|steps| steps.iter().find(|step| step["type"] == "model_output"))
            .and_then(|step| step["content"].as_array())
            .and_then(|items| items.iter().find_map(|item| item["text"].as_str())),
    }
    .context("AI provider returned no response")?
    .trim();
    ensure!(!answer.is_empty(), "AI provider returned an empty response");
    Ok(answer.to_string())
}

/// The instruction for turning a plain-language request into a query. Built from the field
/// catalogue, so it cannot drift from the grammar the parser accepts.
fn system_prompt() -> String {
    let fields = crate::k8s::traffic_query::FIELDS
        .iter()
        .map(|f| {
            let names = std::iter::once(f.name).chain(f.aliases.iter().copied()).collect::<Vec<_>>().join("/");
            format!("- {names}: {}", f.help)
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "Turn the user's request into exactly one Kaleido traffic query. \
Reply with the query on a single line and nothing else: no markdown, no quotes, no explanation.

Grammar
- Terms are field:value joined by spaces, which means AND: status:5xx method:POST.
- OR between terms, parentheses to group: status:5xx OR status:4xx.
- A leading minus excludes a term: -path:/health*.
- Operators: : substring match, case-insensitive; = exact; ~ regular expression; > >= < <= for numbers; \
400..499 range; commas mean any of: method:GET,HEAD; * wildcard, then the whole value has to fit: path:/api/*.
- A bare word or \"quoted phrase\" searches all of a call's text and the names at both ends.
- Numbers take units: latency:>250ms, size:>1KiB, age:<5m. age is how long ago the call happened.
- A field a call doesn't have never matches it: status:500 skips DNS lookups, and -status:500 keeps them.

Fields
{fields}

Guidance
- General failures are error:true; use status, grpc or rcode only when the request names that kind of failure.
- Slow means latency; use a threshold such as latency:>500ms unless the request gives one.
- Recent, or last N minutes, is age:<Nm; leave age out when no time is meant.
- The capture context lists the services and namespaces this capture holds. Use those exact names when \
they clearly match the request, and never invent names.
- If the request adjusts the current query, keep its terms and change only what is asked.
- Prefer two or three sharp terms over a long query; when the request is ambiguous, return the broadest \
useful query.

Examples (request -> query)
failed requests -> error:true
5xx from checkout in the last five minutes -> status:5xx dst:checkout age:<5m
slow gRPC calls -> proto:grpc latency:>500ms
failed DNS lookups -> proto:dns rcode:NXDOMAIN
POSTs except health checks -> method:POST -path:/health*
errors between the shop and billing namespaces -> error:true src.ns:shop dst.ns:billing
requests carrying an authorization header -> req.header:authorization
large responses -> size:>100KiB"
    )
}

fn suggest_query_sync(
    provider: Provider,
    endpoint: String,
    model: String,
    key: String,
    question: String,
    context: String,
) -> anyhow::Result<String> {
    let system_prompt = system_prompt();
    let question = if context.trim().is_empty() {
        question
    } else {
        format!("{}\n\nCapture context:\n{}", question.trim(), context.trim())
    };
    let endpoint = endpoint.trim().trim_end_matches('/');
    let (url, request_body) = match provider.api() {
        Api::OpenAiCompatible => (
            format!("{endpoint}/chat/completions"),
            json!({
                "model": model,
                "temperature": 0,
                "max_tokens": 1024,
                "messages": [
                    {"role":"system","content":system_prompt},
                    {"role":"user","content":question}
                ]
            }),
        ),
        Api::Anthropic => (
            format!("{}/v1/messages", endpoint.trim_end_matches("/v1")),
            json!({
                "model": model,
                "max_tokens": 1024,
                "temperature": 0,
                "system": system_prompt,
                "messages": [{"role":"user","content":question}]
            }),
        ),
        Api::Gemini => (
            format!("{endpoint}/interactions"),
            json!({
                "model": model,
                "input": question,
                "system_instruction": system_prompt,
                "generation_config":{"temperature":0,"max_output_tokens":1024},
                "store": false
            }),
        ),
    };
    let mut request = ureq::post(url);
    request = match provider.api() {
        Api::OpenAiCompatible => request.header("Authorization", &format!("Bearer {key}")),
        Api::Anthropic => request
            .header("x-api-key", &key)
            .header("anthropic-version", "2023-06-01"),
        Api::Gemini => request.header("x-goog-api-key", &key),
    };
    let response = request.send_json(request_body).context("send request to AI provider")?;
    let body: Value = response.into_body().read_json().context("read AI provider response")?;
    let content = match provider.api() {
        Api::OpenAiCompatible => body["choices"][0]["message"]["content"].as_str(),
        Api::Anthropic => body["content"]
            .as_array()
            .and_then(|items| items.iter().find_map(|item| item["text"].as_str())),
        Api::Gemini => body["steps"]
            .as_array()
            .and_then(|steps| steps.iter().find(|step| step["type"] == "model_output"))
            .and_then(|step| step["content"].as_array())
            .and_then(|items| items.iter().find_map(|item| item["text"].as_str())),
    };
    let content = content
        .map(str::trim)
        .filter(|content| !content.is_empty())
        .ok_or_else(|| {
            let finish = body["choices"][0]["finish_reason"].as_str().unwrap_or("unknown");
            let reasoning = body["choices"][0]["message"]["reasoning_content"]
                .as_str()
                .is_some_and(|text| !text.trim().is_empty());
            anyhow::anyhow!(
                "AI provider returned no query text (finish reason: {finish}, reasoning-only response: {reasoning})"
            )
        })?;
    let query = content
        .strip_prefix("```")
        .and_then(|text| text.strip_suffix("```"))
        .unwrap_or(content)
        .trim();
    // Some models label the answer despite being told not to.
    let query = query
        .strip_prefix("Query:")
        .or_else(|| query.strip_prefix("query:"))
        .map(str::trim)
        .unwrap_or(query);
    ensure!(!query.is_empty(), "AI provider returned an empty query");
    ensure!(query.len() <= 512, "AI query is too long");
    crate::k8s::traffic_query::Query::parse(query)
        .map_err(|error| anyhow::anyhow!("AI returned an invalid traffic query: {}", error.message))?;
    Ok(query.to_string())
}

/// The token budget for agent turns and one-shot completions.
const AGENT_MAX_TOKENS: u32 = 2048;
/// The agent's tools can take a while, but a hung provider must not wedge the chat page forever.
const AGENT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(180);
/// How many times one request may try, counting the first send: a rate-limit blip or a dropped
/// connection should not surface as a chat error when a short backoff fixes it.
const RETRY_ATTEMPTS: u32 = 3;
/// The backoff before the second and third tries.
const RETRY_BACKOFF: std::time::Duration = std::time::Duration::from_millis(600);

/// Tool result bodies sent back to a provider are capped, so one huge object cannot eat the
/// whole context window.
const TOOL_BODY_CAP: usize = 40_000;

/// One tool the agent may call. `write` tools require UI approval and an RBAC precheck before
/// they run; the executor and the precheck live in [`crate::ai::tools`].
#[derive(Clone)]
pub struct ToolDef {
    pub name: &'static str,
    pub description: &'static str,
    /// JSON schema (wire-format neutral) describing the arguments object.
    pub parameters: Value,
    /// Write tools require UI approval + an RBAC precheck before they run.
    pub write: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

/// An image attached to a user turn, already decoded, downscaled and encoded for the wire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachedImage {
    /// `"image/png"` or `"image/jpeg"`.
    pub media_type: String,
    /// The encoded image, base64.
    pub data: String,
}

/// Wire-neutral conversation turn; converted per provider format inside agent_turn.
#[derive(Debug, Clone, PartialEq)]
pub enum ChatTurn {
    User { text: String, images: Vec<AttachedImage> },
    Assistant { text: String, tool_calls: Vec<ToolCall> },
    ToolResult { call: ToolCall, ok: bool, body: String },
}

#[derive(Debug, PartialEq)]
pub enum TurnOutput {
    Text(String),
    /// The prose the model wrote alongside its calls, kept so it can stay in the transcript.
    ToolCalls { text: String, calls: Vec<ToolCall> },
}

/// One turn of the agent loop: sends the conversation so far plus the tool catalogue and
/// returns either the assistant's text or the tool calls it wants executed.
pub async fn agent_turn(
    provider: Provider,
    endpoint: String,
    model: String,
    key: String,
    system: String,
    turns: &[ChatTurn],
    tools: &[ToolDef],
) -> anyhow::Result<TurnOutput> {
    let turns = turns.to_vec();
    let tools = tools.to_vec();
    tokio::task::spawn_blocking(move || agent_turn_sync(provider, endpoint, model, key, system, turns, tools))
        .await
        .context("AI agent task failed")?
}

/// One-shot completion with a system prompt; backs the explain/summarize features.
pub async fn complete(
    provider: Provider,
    endpoint: String,
    model: String,
    key: String,
    system: String,
    question: String,
) -> anyhow::Result<String> {
    tokio::task::spawn_blocking(move || complete_sync(provider, endpoint, model, key, system, question))
        .await
        .context("AI request task failed")?
}

/// Truncates a tool result body to [`TOOL_BODY_CAP`] characters without cutting a UTF-8
/// character in half.
fn bounded_body(body: &str) -> String {
    if body.len() <= TOOL_BODY_CAP {
        return body.to_string();
    }
    let mut end = TOOL_BODY_CAP;
    while !body.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n…[truncated at {TOOL_BODY_CAP} characters]", &body[..end])
}

/// Whether a provider failure is worth retrying: rate limits, server errors and dropped
/// connections are transient; a rejected request, a timeout or an unreachable host are not — the
/// user should see those instead of waiting through the backoff.
fn transient(error: &ureq::Error) -> bool {
    match error {
        ureq::Error::StatusCode(status) => *status == 429 || *status >= 500,
        ureq::Error::Io(_) => true,
        _ => false,
    }
}

/// Sends one request and reads its JSON reply, retrying the transient failures [`transient`]
/// names with a growing backoff. `build` rebuilds the request per attempt, since a `ureq` request
/// is consumed by its send; the timeout applies to every attempt.
fn send_with_retry(
    build: impl Fn() -> ureq::RequestBuilder<ureq::typestate::WithBody>,
    body: &Value,
    timeout: std::time::Duration,
    context: &'static str,
) -> anyhow::Result<Value> {
    let mut attempt = 0;
    loop {
        match build()
            .config()
            .timeout_per_call(Some(timeout))
            .build()
            .send_json(body)
        {
            Ok(response) => {
                return response.into_body().read_json().context("read AI provider response");
            }
            Err(error) => {
                attempt += 1;
                if attempt >= RETRY_ATTEMPTS || !transient(&error) {
                    return Err(anyhow::Error::new(error).context(context));
                }
                std::thread::sleep(RETRY_BACKOFF * attempt);
            }
        }
    }
}

/// Tool arguments arrive as a JSON object, or as a JSON string (OpenAI-compatible wire format).
/// Anything unparseable, or anything that parses to something other than an object, becomes an
/// empty object, so the executor reports the missing arguments instead of the turn failing.
fn parse_arguments(raw: Value) -> Value {
    match raw {
        object @ Value::Object(_) => object,
        Value::String(text) => match serde_json::from_str(&text) {
            Ok(object @ Value::Object(_)) => object,
            _ => json!({}),
        },
        _ => json!({}),
    }
}

/// The OpenAI-compatible `messages` array, system prompt first.
fn openai_messages(system: &str, turns: &[ChatTurn]) -> Vec<Value> {
    let mut messages = vec![json!({"role":"system","content":system})];
    for turn in turns {
        match turn {
            ChatTurn::User { text, images } => {
                // A user message with images goes out as a parts array; without them the plain
                // string stays exactly as before.
                let content = if images.is_empty() {
                    json!(text)
                } else {
                    let mut parts = Vec::new();
                    if !text.trim().is_empty() {
                        parts.push(json!({"type":"text","text":text}));
                    }
                    for image in images {
                        parts.push(json!({
                            "type":"image_url",
                            "image_url":{"url":format!("data:{};base64,{}", image.media_type, image.data)},
                        }));
                    }
                    json!(parts)
                };
                messages.push(json!({"role":"user","content":content}));
            }
            ChatTurn::Assistant { text, tool_calls } => {
                let calls: Vec<_> = tool_calls
                    .iter()
                    .map(|call| {
                        json!({
                            "id": call.id,
                            "type": "function",
                            "function": {"name": call.name, "arguments": call.arguments.to_string()},
                        })
                    })
                    .collect();
                // A content of null is what the API expects for calls without prose around them.
                let content = if text.trim().is_empty() { Value::Null } else { json!(text) };
                messages.push(json!({"role":"assistant","content":content,"tool_calls":calls}));
            }
            ChatTurn::ToolResult { call, ok, body } => {
                let content = if *ok { bounded_body(body) } else { format!("ERROR: {}", bounded_body(body)) };
                messages.push(json!({"role":"tool","tool_call_id":call.id,"content":content}));
            }
        }
    }
    messages
}

fn openai_tools(tools: &[ToolDef]) -> Vec<Value> {
    tools
        .iter()
        .map(|tool| {
            json!({
                "type": "function",
                "function": {"name": tool.name, "description": tool.description, "parameters": tool.parameters},
            })
        })
        .collect()
}

/// Message content can be a plain string or a parts array, depending on the provider.
fn openai_text(message: &Value) -> Option<String> {
    match &message["content"] {
        Value::String(text) => Some(text.clone()),
        Value::Array(parts) => Some(
            parts
                .iter()
                .filter_map(|part| part["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        _ => None,
    }
}

fn agent_turn_sync(
    provider: Provider,
    endpoint: String,
    model: String,
    key: String,
    system: String,
    turns: Vec<ChatTurn>,
    tools: Vec<ToolDef>,
) -> anyhow::Result<TurnOutput> {
    let endpoint = endpoint.trim().trim_end_matches('/');
    let (url, request_body) = match provider.api() {
        Api::OpenAiCompatible => {
            let mut body = json!({
                "model": model,
                "messages": openai_messages(&system, &turns),
                "max_tokens": AGENT_MAX_TOKENS,
            });
            if !tools.is_empty() {
                body["tools"] = json!(openai_tools(&tools));
            }
            (format!("{endpoint}/chat/completions"), body)
        }
        Api::Anthropic => {
            let mut body = json!({
                "model": model,
                "max_tokens": AGENT_MAX_TOKENS,
                "system": system,
                "messages": anthropic_messages(&turns),
            });
            if !tools.is_empty() {
                body["tools"] = json!(anthropic_tools(&tools));
            }
            (format!("{}/v1/messages", endpoint.trim_end_matches("/v1")), body)
        }
        Api::Gemini => {
            let mut body = json!({
                "model": model,
                "input": gemini_input(&turns),
                "system_instruction": system,
                "generation_config": {"max_output_tokens": AGENT_MAX_TOKENS},
                "store": false,
            });
            if !tools.is_empty() {
                body["tools"] = json!(gemini_tools(&tools));
            }
            (format!("{endpoint}/interactions"), body)
        }
    };
    let body = send_with_retry(
        move || {
            let mut request = ureq::post(url.clone());
            request = match provider.api() {
                Api::OpenAiCompatible => request.header("Authorization", &format!("Bearer {key}")),
                Api::Anthropic => request
                    .header("x-api-key", &key)
                    .header("anthropic-version", "2023-06-01"),
                Api::Gemini => request.header("x-goog-api-key", &key),
            };
            request
        },
        &request_body,
        AGENT_TIMEOUT,
        "send agent turn to AI provider",
    )?;
    match provider.api() {
        Api::OpenAiCompatible => openai_output(&body),
        Api::Anthropic => anthropic_output(&body),
        Api::Gemini => gemini_output(&body),
    }
}

/// The OpenAI-compatible answer: a non-empty `tool_calls` array wins over text, but the text
/// travels with the calls so it can stay in the transcript.
fn openai_output(body: &Value) -> anyhow::Result<TurnOutput> {
    let message = &body["choices"][0]["message"];
    let text = openai_text(message)
        .unwrap_or_default()
        .trim()
        .to_string();
    if let Some(calls) = message["tool_calls"].as_array().filter(|calls| !calls.is_empty()) {
        return Ok(TurnOutput::ToolCalls {
            text,
            calls: calls
                .iter()
                .enumerate()
                .map(|(index, call)| ToolCall {
                    id: call["id"]
                        .as_str()
                        .map(str::trim)
                        .filter(|id| !id.is_empty())
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("call-{}", index + 1)),
                    name: call["function"]["name"].as_str().unwrap_or_default().to_string(),
                    arguments: parse_arguments(call["function"]["arguments"].clone()),
                })
                .collect(),
        });
    }
    ensure!(!text.is_empty(), "AI provider returned no response");
    Ok(TurnOutput::Text(text))
}

/// Anthropic turns: tool results are user turns carrying `tool_result` blocks. Consecutive
/// results are merged into one user message, since the API requires roles to alternate.
fn anthropic_messages(turns: &[ChatTurn]) -> Vec<Value> {
    fn flush(pending: &mut Vec<Value>, messages: &mut Vec<Value>) {
        if !pending.is_empty() {
            messages.push(json!({"role":"user","content":std::mem::take(pending)}));
        }
    }
    let mut messages = Vec::new();
    let mut pending = Vec::new();
    for turn in turns {
        match turn {
            ChatTurn::User { text, images } => {
                flush(&mut pending, &mut messages);
                let content = if images.is_empty() {
                    json!(text)
                } else {
                    // Image blocks first, then the text the user wrote, if any.
                    let mut parts: Vec<Value> = images
                        .iter()
                        .map(|image| {
                            json!({
                                "type":"image",
                                "source":{"type":"base64","media_type":image.media_type,"data":image.data},
                            })
                        })
                        .collect();
                    if !text.trim().is_empty() {
                        parts.push(json!({"type":"text","text":text}));
                    }
                    json!(parts)
                };
                messages.push(json!({"role":"user","content":content}));
            }
            ChatTurn::Assistant { text, tool_calls } => {
                flush(&mut pending, &mut messages);
                let mut content = Vec::new();
                if !text.trim().is_empty() {
                    content.push(json!({"type":"text","text":text}));
                }
                for call in tool_calls {
                    content.push(json!({"type":"tool_use","id":call.id,"name":call.name,"input":call.arguments}));
                }
                messages.push(json!({"role":"assistant","content":content}));
            }
            ChatTurn::ToolResult { call, ok, body } => pending.push(json!({
                "type":"tool_result",
                "tool_use_id":call.id,
                "is_error":!ok,
                "content":[{"type":"text","text":bounded_body(body)}],
            })),
        }
    }
    flush(&mut pending, &mut messages);
    messages
}

fn anthropic_tools(tools: &[ToolDef]) -> Vec<Value> {
    tools
        .iter()
        .map(|tool| json!({"name":tool.name,"description":tool.description,"input_schema":tool.parameters}))
        .collect()
}

fn anthropic_output(body: &Value) -> anyhow::Result<TurnOutput> {
    let blocks = body["content"]
        .as_array()
        .context("AI provider returned no response")?;
    let calls: Vec<_> = blocks
        .iter()
        .filter(|block| block["type"] == "tool_use")
        .enumerate()
        .map(|(index, block)| ToolCall {
            id: block["id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("call-{}", index + 1)),
            name: block["name"].as_str().unwrap_or_default().to_string(),
            arguments: parse_arguments(block["input"].clone()),
        })
        .collect();
    if !calls.is_empty() {
        let text = blocks
            .iter()
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_string();
        return Ok(TurnOutput::ToolCalls { text, calls });
    }
    let text = blocks
        .iter()
        .filter_map(|block| block["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string();
    ensure!(!text.is_empty(), "AI provider returned no response");
    Ok(TurnOutput::Text(text))
}

/// Gemini Interactions request history: model turns replay the function calls they made, and
/// each function result becomes its own `function_result` input item.
fn gemini_input(turns: &[ChatTurn]) -> Vec<Value> {
    let mut input = Vec::new();
    for turn in turns {
        match turn {
            ChatTurn::User { text, images } => {
                // The Interactions API takes inline data parts; the field casing matches the
                // camelCase shapes read back from the replies (`functionCall` and friends).
                let mut content: Vec<Value> = images
                    .iter()
                    .map(|image| {
                        json!({
                            "type":"image",
                            "inlineData":{"mimeType":image.media_type,"data":image.data},
                        })
                    })
                    .collect();
                if !text.trim().is_empty() || images.is_empty() {
                    content.push(json!({"type":"text","text":text}));
                }
                input.push(json!({"role":"user","content":content}));
            }
            ChatTurn::Assistant { text, tool_calls } => {
                let mut content = Vec::new();
                if !text.trim().is_empty() {
                    content.push(json!({"type":"text","text":text}));
                }
                for call in tool_calls {
                    content.push(json!({"type":"function_call","name":call.name,"arguments":call.arguments,"call_id":call.id}));
                }
                input.push(json!({"role":"model","content":content}));
            }
            ChatTurn::ToolResult { call, ok, body } => {
                let text = if *ok { bounded_body(body) } else { format!("ERROR: {}", bounded_body(body)) };
                input.push(json!({
                    "type":"function_result",
                    "name":call.name,
                    "call_id":call.id,
                    "result":[{"type":"text","text":text}],
                }));
            }
        }
    }
    input
}

/// The Interactions API takes a flat function tool list.
fn gemini_tools(tools: &[ToolDef]) -> Vec<Value> {
    tools
        .iter()
        .map(|tool| json!({"type":"function","name":tool.name,"description":tool.description,"parameters":tool.parameters}))
        .collect()
}

/// One tool call from a Gemini step or content part. Both the step-level
/// (`{"type":"function_call","name",…,"arguments":{…}}`) and the part-level
/// (`{"functionCall":{"name","args"}}`) shapes are accepted.
fn gemini_call(value: &Value, index: usize) -> Option<ToolCall> {
    let call = if value.get("functionCall").is_some() {
        &value["functionCall"]
    } else if value["type"] == "function_call" {
        value
    } else {
        return None;
    };
    let name = call["name"].as_str()?;
    if name.is_empty() {
        return None;
    }
    let raw = if call["arguments"].is_null() { &call["args"] } else { &call["arguments"] };
    let id = call["id"]
        .as_str()
        .or_else(|| call["call_id"].as_str())
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("f{}", index + 1));
    Some(ToolCall {
        id,
        name: name.to_string(),
        arguments: parse_arguments(raw.clone()),
    })
}

/// The Interactions reply: function calls are searched for across the `steps` timeline, so a
/// step-level or part-level shape both work; text comes from `output_text` or `model_output`.
fn gemini_output(body: &Value) -> anyhow::Result<TurnOutput> {
    let steps = body["steps"].as_array();
    let mut calls = Vec::new();
    if let Some(steps) = steps {
        for (index, step) in steps.iter().enumerate() {
            if let Some(call) = gemini_call(step, index) {
                calls.push(call);
            }
            for part in step["content"].as_array().unwrap_or(&Vec::new()) {
                if let Some(call) = gemini_call(part, calls.len()) {
                    calls.push(call);
                }
            }
        }
    }
    let text = body["output_text"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| {
            steps
                .unwrap_or(&Vec::new())
                .iter()
                .filter(|step| step["type"] == "model_output")
                .filter_map(|step| step["content"].as_array())
                .flat_map(|parts| parts.iter().filter_map(|part| part["text"].as_str()))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .trim()
        .to_string();
    if !calls.is_empty() {
        return Ok(TurnOutput::ToolCalls { text, calls });
    }
    ensure!(!text.is_empty(), "AI provider returned no response");
    Ok(TurnOutput::Text(text))
}

fn complete_sync(
    provider: Provider,
    endpoint: String,
    model: String,
    key: String,
    system: String,
    question: String,
) -> anyhow::Result<String> {
    let endpoint = endpoint.trim().trim_end_matches('/');
    let (url, request_body) = match provider.api() {
        Api::OpenAiCompatible => (
            format!("{endpoint}/chat/completions"),
            json!({
                "model": model,
                "max_tokens": AGENT_MAX_TOKENS,
                "messages": [
                    {"role":"system","content":system},
                    {"role":"user","content":question}
                ]
            }),
        ),
        Api::Anthropic => (
            format!("{}/v1/messages", endpoint.trim_end_matches("/v1")),
            json!({
                "model": model,
                "max_tokens": AGENT_MAX_TOKENS,
                "system": system,
                "messages": [{"role":"user","content":question}]
            }),
        ),
        Api::Gemini => (
            format!("{endpoint}/interactions"),
            json!({
                "model": model,
                "input": question,
                "system_instruction": system,
                "generation_config":{"max_output_tokens":AGENT_MAX_TOKENS},
                "store": false
            }),
        ),
    };
    let body = send_with_retry(
        move || {
            let mut request = ureq::post(url.clone());
            request = match provider.api() {
                Api::OpenAiCompatible => request.header("Authorization", &format!("Bearer {key}")),
                Api::Anthropic => request
                    .header("x-api-key", &key)
                    .header("anthropic-version", "2023-06-01"),
                Api::Gemini => request.header("x-goog-api-key", &key),
            };
            request
        },
        &request_body,
        AGENT_TIMEOUT,
        "send request to AI provider",
    )?;
    let answer = match provider.api() {
        Api::OpenAiCompatible => openai_text(&body["choices"][0]["message"]),
        Api::Anthropic => Some(
            body["content"]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item["text"].as_str())
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default(),
        ),
        Api::Gemini => body["output_text"].as_str().map(str::to_owned).or_else(|| {
            Some(
                body["steps"]
                    .as_array()?
                    .iter()
                    .filter(|step| step["type"] == "model_output")
                    .filter_map(|step| step["content"].as_array())
                    .flat_map(|items| items.iter().filter_map(|item| item["text"].as_str()))
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
        }),
    }
    .unwrap_or_default()
    .trim()
    .to_string();
    ensure!(!answer.is_empty(), "AI provider returned an empty response");
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn openai_wire_carries_the_whole_conversation() {
        let turns = vec![
            ChatTurn::User { text: "why is checkout slow".into(), images: Vec::new() },
            ChatTurn::Assistant {
                text: "let me look".into(),
                tool_calls: vec![ToolCall {
                    id: "t1".into(),
                    name: "get_pod_logs".into(),
                    arguments: json!({"namespace":"shop","pod":"checkout-1"}),
                }],
            },
            ChatTurn::ToolResult {
                call: ToolCall { id: "t1".into(), name: "get_pod_logs".into(), arguments: json!({}) },
                ok: false,
                body: "forbidden".into(),
            },
        ];
        let messages = openai_messages("be brief", &turns);
        assert_eq!(messages[0], json!({"role":"system","content":"be brief"}));
        assert_eq!(messages[1], json!({"role":"user","content":"why is checkout slow"}));
        assert_eq!(
            messages[2],
            json!({
                "role":"assistant",
                "content":"let me look",
                "tool_calls":[{"id":"t1","type":"function","function":{"name":"get_pod_logs","arguments":"{\"namespace\":\"shop\",\"pod\":\"checkout-1\"}"}}],
            })
        );
        assert_eq!(
            messages[3],
            json!({"role":"tool","tool_call_id":"t1","content":"ERROR: forbidden"}),
        );
        let def = ToolDef { name: "t", description: "d", parameters: json!({"type":"object"}), write: false };
        assert_eq!(
            openai_tools(&[def])[0],
            json!({"type":"function","function":{"name":"t","description":"d","parameters":{"type":"object"}}}),
        );
    }

    #[test]
    fn anthropic_wire_maps_tool_results_to_user_turns() {
        let turns = vec![
            ChatTurn::Assistant {
                text: String::new(),
                tool_calls: vec![ToolCall { id: "u1".into(), name: "scale".into(), arguments: json!({"replicas":2}) }],
            },
            ChatTurn::ToolResult {
                call: ToolCall { id: "u1".into(), name: "scale".into(), arguments: json!({}) },
                ok: true,
                body: "done".into(),
            },
        ];
        let messages = anthropic_messages(&turns);
        assert_eq!(
            messages[0],
            json!({"role":"assistant","content":[{"type":"tool_use","id":"u1","name":"scale","input":{"replicas":2}}]}),
        );
        assert_eq!(
            messages[1],
            json!({"role":"user","content":[{"type":"tool_result","tool_use_id":"u1","is_error":false,"content":[{"type":"text","text":"done"}]}]}),
        );
    }

    #[test]
    fn gemini_output_finds_calls_in_both_step_shapes() {
        let body = json!({
            "steps": [
                {"type":"user_input","content":[{"type":"text","text":"hi"}]},
                {"type":"function_call","name":"a","arguments":{"x":1},"id":"abc"},
                {"type":"model_output","content":[{"functionCall":{"name":"b","args":{"y":2}}}]},
            ],
        });
        match gemini_output(&body).unwrap() {
            TurnOutput::ToolCalls { calls, .. } => {
                assert_eq!(calls[0].id, "abc");
                assert_eq!(calls[0].name, "a");
                assert_eq!(calls[0].arguments, json!({"x":1}));
                assert_eq!(calls[1].name, "b");
                assert_eq!(calls[1].arguments, json!({"y":2}));
                assert!(calls[1].id.starts_with('f'));
            }
            other => panic!("expected tool calls, got {other:?}"),
        }
    }

    #[test]
    fn gemini_output_prefers_output_text_and_steps_fallback() {
        assert_eq!(
            gemini_output(&json!({"output_text":" hello "})).unwrap(),
            TurnOutput::Text("hello".into())
        );
        assert_eq!(
            gemini_output(&json!({"steps":[{"type":"model_output","content":[{"type":"text","text":"a"},{"type":"text","text":"b"}]}]}))
                .unwrap(),
            TurnOutput::Text("a\nb".into())
        );
    }

    #[test]
    fn anthropic_merges_consecutive_tool_results_into_one_user_turn() {
        let turns = vec![
            ChatTurn::Assistant {
                text: String::new(),
                tool_calls: vec![
                    ToolCall { id: "a".into(), name: "x".into(), arguments: json!({}) },
                    ToolCall { id: "b".into(), name: "y".into(), arguments: json!({}) },
                ],
            },
            ChatTurn::ToolResult {
                call: ToolCall { id: "a".into(), name: "x".into(), arguments: json!({}) },
                ok: true,
                body: "one".into(),
            },
            ChatTurn::ToolResult {
                call: ToolCall { id: "b".into(), name: "y".into(), arguments: json!({}) },
                ok: false,
                body: "two".into(),
            },
        ];
        let messages = anthropic_messages(&turns);
        assert_eq!(messages.len(), 2, "one assistant turn, one merged user turn");
        assert_eq!(messages[1]["role"], "user");
        let content = messages[1]["content"].as_array().unwrap();
        assert_eq!(content.len(), 2);
        assert_eq!(content[0]["tool_use_id"], "a");
        assert_eq!(content[0]["is_error"], false);
        assert_eq!(content[1]["tool_use_id"], "b");
        assert_eq!(content[1]["is_error"], true);
    }

    #[test]
    fn arguments_arrive_as_object_or_string() {
        assert_eq!(parse_arguments(json!({"a":1})), json!({"a":1}));
        assert_eq!(parse_arguments(json!("\"str\"")), json!({}));
        assert_eq!(parse_arguments(json!("{\"a\":1}")), json!({"a":1}));
        assert_eq!(parse_arguments(json!("{oops")), json!({}));
        assert_eq!(parse_arguments(Value::Null), json!({}));
    }

    #[test]
    fn tool_bodies_are_capped_without_cutting_characters() {
        assert_eq!(bounded_body("short"), "short");
        let multibyte = "é".repeat(TOOL_BODY_CAP);
        let cut = bounded_body(&multibyte);
        assert!(cut.ends_with("[truncated at 40000 characters]"));
        assert!(cut.chars().all(|c| c == 'é' || c == '…' || c == '\n' || c.is_ascii()));
        assert!(cut.len() <= TOOL_BODY_CAP + 60);
    }

    #[test]
    fn user_images_become_provider_parts() {
        let image = AttachedImage { media_type: "image/png".into(), data: "aGk=".into() };
        let turns = vec![ChatTurn::User { text: "what is this".into(), images: vec![image] }];

        let openai = openai_messages("be brief", &turns);
        let content = openai[1]["content"].as_array().unwrap();
        assert_eq!(content[0], json!({"type":"text","text":"what is this"}));
        assert_eq!(
            content[1],
            json!({"type":"image_url","image_url":{"url":"data:image/png;base64,aGk="}})
        );

        let anthropic = anthropic_messages(&turns);
        let content = anthropic[0]["content"].as_array().unwrap();
        assert_eq!(content[0]["type"], "image");
        assert_eq!(content[0]["source"]["media_type"], "image/png");
        assert_eq!(content[0]["source"]["data"], "aGk=");
        assert_eq!(content[1], json!({"type":"text","text":"what is this"}));

        let gemini = gemini_input(&turns);
        let content = gemini[0]["content"].as_array().unwrap();
        assert_eq!(content[0]["type"], "image");
        assert_eq!(content[0]["inlineData"]["mimeType"], "image/png");
        assert_eq!(content[0]["inlineData"]["data"], "aGk=");
        assert_eq!(content[1], json!({"type":"text","text":"what is this"}));
    }

    #[test]
    fn a_user_turn_without_images_keeps_the_plain_string_content() {
        let turns = vec![ChatTurn::User { text: "hello".into(), images: Vec::new() }];
        assert_eq!(openai_messages("s", &turns)[1]["content"], json!("hello"));
        assert_eq!(anthropic_messages(&turns)[0]["content"], json!("hello"));
        assert_eq!(
            gemini_input(&turns)[0]["content"],
            json!([{"type":"text","text":"hello"}])
        );
    }

    #[test]
    fn tool_calls_round_trip_through_json() {
        let call = ToolCall { id: "t".into(), name: "scale".into(), arguments: json!({"replicas":2}) };
        let back: ToolCall = serde_json::from_str(&serde_json::to_string(&call).unwrap()).unwrap();
        assert_eq!(back, call);
    }

    #[test]
    fn openai_calls_without_prose_use_null_content() {
        let turns = vec![ChatTurn::Assistant {
            text: String::new(),
            tool_calls: vec![ToolCall { id: "t".into(), name: "x".into(), arguments: json!({}) }],
        }];
        assert_eq!(openai_messages("s", &turns)[1]["content"], Value::Null);
    }
}
