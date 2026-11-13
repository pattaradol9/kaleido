//! BYOK support for the Traffic query helper. The API key lives in the OS credential store;
//! requests contain only the user's question, never captured traffic.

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
