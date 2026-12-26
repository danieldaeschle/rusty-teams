use serde_json::{Value, json};

use crate::profile::{AgentBackend, AgentProfile};

const TURN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);
const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
const ANTHROPIC_VERSION: &str = "2023-06-01";
const ANTHROPIC_URL: &str = "https://api.anthropic.com/v1/messages";
const MAX_TOKENS: u32 = 4096;
const USER_AGENT: &str = concat!("rusty-teams/", env!("CARGO_PKG_VERSION"));
const OPENCODE_SESSION_HEADER: &str = "x-opencode-session";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatRole {
    User,
    Assistant,
    Tool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatMessage {
    pub role: ChatRole,
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
    pub tool_call_id: String,
}

impl ChatMessage {
    pub fn user(text: impl Into<String>) -> Self {
        Self {
            role: ChatRole::User,
            text: text.into(),
            tool_calls: Vec::new(),
            tool_call_id: String::new(),
        }
    }

    pub fn assistant(text: impl Into<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self {
            role: ChatRole::Assistant,
            text: text.into(),
            tool_calls,
            tool_call_id: String::new(),
        }
    }

    pub fn tool(id: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            role: ChatRole::Tool,
            text: text.into(),
            tool_calls: Vec::new(),
            tool_call_id: id.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatReply {
    Text(String),
    Tools { text: String, calls: Vec<ToolCall> },
}

pub async fn complete_text(
    profile: &AgentProfile,
    system: &str,
    user: &str,
) -> Result<String, String> {
    match next_turn(profile, system, &[ChatMessage::user(user)], &[], None).await? {
        ChatReply::Text(text) => Ok(text),
        ChatReply::Tools { text, .. } => Ok(text),
    }
}

pub async fn next_turn(
    profile: &AgentProfile,
    system: &str,
    messages: &[ChatMessage],
    tools: &[ToolSpec],
    session_id: Option<&str>,
) -> Result<ChatReply, String> {
    let body = match &profile.backend {
        AgentBackend::OpenAi { .. } => openai_body(system, messages, tools),
        AgentBackend::Anthropic { .. } => anthropic_body(profile, system, messages, tools)?,
        AgentBackend::Command => return Err("this agent is a command, not a chat API".to_owned()),
    };
    let value = post(profile, &body, session_id).await?;
    match &profile.backend {
        AgentBackend::OpenAi { .. } => parse_openai(&value),
        AgentBackend::Anthropic { .. } => parse_anthropic(&value),
        AgentBackend::Command => unreachable!(),
    }
}

const MODEL_LIST_LIMIT: usize = 400;

pub async fn list_models(profile: &AgentProfile) -> Result<Vec<String>, String> {
    let (url, key, anthropic) = models_endpoint(profile)?;
    let value = get(&key, &url, anthropic).await?;
    let mut names = model_names(&value);
    names.sort_by(|left, right| left.to_ascii_lowercase().cmp(&right.to_ascii_lowercase()));
    names.dedup();
    names.truncate(MODEL_LIST_LIMIT);
    if names.is_empty() {
        return Err("the endpoint listed no models".to_owned());
    }
    Ok(names)
}

fn models_endpoint(profile: &AgentProfile) -> Result<(String, String, bool), String> {
    match &profile.backend {
        AgentBackend::OpenAi {
            base_url, api_key, ..
        } => Ok((
            request_url(base_url, models_url(base_url))?,
            api_key.clone(),
            false,
        )),
        AgentBackend::Anthropic { api_key, .. } => {
            if api_key.trim().is_empty() {
                return Err("the Anthropic key is empty".to_owned());
            }
            Ok((
                "https://api.anthropic.com/v1/models".to_owned(),
                api_key.clone(),
                true,
            ))
        }
        AgentBackend::Command => Err("this agent is a command".to_owned()),
    }
}

fn openai_body(system: &str, messages: &[ChatMessage], tools: &[ToolSpec]) -> Value {
    let mut chat = Vec::new();
    if !system.is_empty() {
        chat.push(json!({"role": "system", "content": system}));
    }
    for message in messages {
        match message.role {
            ChatRole::User => chat.push(json!({"role": "user", "content": message.text})),
            ChatRole::Tool => chat.push(json!({
                "role": "tool",
                "tool_call_id": message.tool_call_id,
                "content": message.text,
            })),
            ChatRole::Assistant => {
                let mut row = json!({"role": "assistant", "content": message.text});
                if !message.tool_calls.is_empty() {
                    row["tool_calls"] = Value::Array(
                        message
                            .tool_calls
                            .iter()
                            .map(|call| {
                                json!({
                                    "id": call.id,
                                    "type": "function",
                                    "function": { "name": call.name, "arguments": call.arguments },
                                })
                            })
                            .collect(),
                    );
                }
                chat.push(row);
            }
        }
    }
    let mut body = json!({"messages": chat, "stream": false});
    if !tools.is_empty() {
        body["tools"] = Value::Array(
            tools
                .iter()
                .map(|tool| {
                    json!({
                        "type": "function",
                        "function": {
                            "name": tool.name,
                            "description": tool.description,
                            "parameters": tool.parameters,
                        }
                    })
                })
                .collect(),
        );
    }
    body
}

fn anthropic_body(
    profile: &AgentProfile,
    system: &str,
    messages: &[ChatMessage],
    tools: &[ToolSpec],
) -> Result<Value, String> {
    let AgentBackend::Anthropic { model, .. } = &profile.backend else {
        return Err("not an Anthropic profile".to_owned());
    };
    let mut chat = Vec::new();
    for message in messages {
        match message.role {
            ChatRole::User => chat.push(json!({"role": "user", "content": message.text})),
            ChatRole::Tool => chat.push(json!({
                "role": "user",
                "content": [{
                    "type": "tool_result",
                    "tool_use_id": message.tool_call_id,
                    "content": message.text,
                }]
            })),
            ChatRole::Assistant => {
                let mut content = Vec::new();
                if !message.text.is_empty() {
                    content.push(json!({"type": "text", "text": message.text}));
                }
                for call in &message.tool_calls {
                    let input = serde_json::from_str::<Value>(&call.arguments)
                        .unwrap_or(Value::Object(Default::default()));
                    content.push(json!({
                        "type": "tool_use",
                        "id": call.id,
                        "name": call.name,
                        "input": input,
                    }));
                }
                chat.push(json!({"role": "assistant", "content": content}));
            }
        }
    }
    let mut body = json!({
        "model": model,
        "max_tokens": MAX_TOKENS,
        "messages": chat,
    });
    if !system.is_empty() {
        body["system"] = Value::String(system.to_owned());
    }
    if !tools.is_empty() {
        body["tools"] = Value::Array(
            tools
                .iter()
                .map(|tool| {
                    json!({
                        "name": tool.name,
                        "description": tool.description,
                        "input_schema": tool.parameters,
                    })
                })
                .collect(),
        );
    }
    Ok(body)
}

fn chat_url(base_url: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    if base.ends_with("/chat/completions") {
        return base.to_owned();
    }
    // Ollama answers the OpenAI route only under /v1. The model list also
    // accepts the bare port, so a base without /v1 still has to land there.
    if base.contains(":11434") {
        let origin = base.strip_suffix("/v1").unwrap_or(base);
        return format!("{origin}/v1/chat/completions");
    }
    format!("{base}/chat/completions")
}

fn models_url(base_url: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    if base.contains(":11434") {
        let origin = base.trim_end_matches("/v1");
        format!("{origin}/api/tags")
    } else {
        format!("{base}/models")
    }
}

fn is_opencode_host(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    if !matches!(parsed.scheme(), "https" | "http") {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    host == "opencode.ai" || host.ends_with(".opencode.ai")
}

fn build_post_request(
    client: &reqwest::Client,
    profile: &AgentProfile,
    body: &Value,
    session_id: Option<&str>,
) -> Result<reqwest::RequestBuilder, String> {
    let (url, key, anthropic, model) = endpoint(profile)?;
    let mut payload = body.clone();
    if !anthropic {
        payload["model"] = Value::String(model);
    }
    let mut request = client.post(&url).json(&payload);
    request = authorize(request, &key, anthropic);
    if !anthropic && is_opencode_host(&url) {
        let session = session_id
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(crate::new_session_id);
        request = request.header(OPENCODE_SESSION_HEADER, session);
    }
    Ok(request)
}

async fn post(
    profile: &AgentProfile,
    body: &Value,
    session_id: Option<&str>,
) -> Result<Value, String> {
    let client = client(TURN_TIMEOUT, &endpoint(profile)?.0)?;
    let request = build_post_request(&client, profile, body, session_id)?;
    read_json(request).await
}

async fn get(key: &str, url: &str, anthropic: bool) -> Result<Value, String> {
    let client = client(PROBE_TIMEOUT, url)?;
    let request = authorize(client.get(url), key, anthropic);
    read_json(request).await
}

fn endpoint(profile: &AgentProfile) -> Result<(String, String, bool, String), String> {
    match &profile.backend {
        AgentBackend::OpenAi {
            base_url,
            model,
            api_key,
        } => {
            if model.trim().is_empty() {
                return Err("choose a model first".to_owned());
            }
            Ok((
                request_url(base_url, chat_url(base_url))?,
                api_key.clone(),
                false,
                model.clone(),
            ))
        }
        AgentBackend::Anthropic { model, api_key } => {
            if api_key.trim().is_empty() {
                return Err("the Anthropic key is empty".to_owned());
            }
            if model.trim().is_empty() {
                return Err("choose a model first".to_owned());
            }
            Ok((
                ANTHROPIC_URL.to_owned(),
                api_key.clone(),
                true,
                model.clone(),
            ))
        }
        AgentBackend::Command => Err("this agent is a command".to_owned()),
    }
}

fn same_origin(left: &reqwest::Url, right: &reqwest::Url) -> bool {
    left.scheme().eq_ignore_ascii_case(right.scheme())
        && left.host_str().map(str::to_ascii_lowercase)
            == right.host_str().map(str::to_ascii_lowercase)
        && left.port_or_known_default() == right.port_or_known_default()
}

/// `url`, made from the `base_url` in the agent's settings, if it goes to the host named there. An
/// address without one (`http://`) would make the first part of the path the host.
fn request_url(base_url: &str, url: String) -> Result<String, String> {
    let named = reqwest::Url::parse(base_url.trim()).ok();
    let sent = reqwest::Url::parse(&url).ok();
    match (named, sent) {
        (Some(named), Some(sent)) if named.host_str().is_some() && same_origin(&named, &sent) => {
            Ok(url)
        }
        _ => Err(
            "the address of this agent is not complete: it needs https:// (or http://) and a host"
                .to_owned(),
        ),
    }
}

/// Returns true when a request to the API at `base_url` would use unencrypted `http://` to a
/// non-loopback host.
pub fn is_non_loopback_http(base_url: &str) -> bool {
    [
        base_url.to_owned(),
        chat_url(base_url),
        models_url(base_url),
    ]
    .iter()
    .any(|url| is_cleartext_url(url))
}

fn is_cleartext_url(url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(url.trim()) else {
        return false;
    };
    url.scheme().eq_ignore_ascii_case("http") && url.host_str().is_some() && !is_loopback(&url)
}

fn is_loopback(url: &reqwest::Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    bare.eq_ignore_ascii_case("localhost")
        || bare
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// For requests to `url`. One to this computer goes past the proxy of the environment: that would
/// get the key and the chat, often unencrypted, and could not reach this computer.
fn client(timeout: std::time::Duration, url: &str) -> Result<reqwest::Client, String> {
    let redirect = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 10 {
            return attempt.error("too many redirects");
        }
        if let Some(initial) = attempt.previous().first()
            && !same_origin(initial, attempt.url())
        {
            return attempt.error("cross-origin redirect refused");
        }
        attempt.follow()
    });
    let mut builder = reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .timeout(timeout)
        .redirect(redirect);
    if reqwest::Url::parse(url).is_ok_and(|url| is_loopback(&url)) {
        builder = builder.no_proxy();
    }
    builder.build().map_err(|error| error.to_string())
}

fn authorize(
    request: reqwest::RequestBuilder,
    key: &str,
    anthropic: bool,
) -> reqwest::RequestBuilder {
    if anthropic {
        return request
            .header("x-api-key", key)
            .header("anthropic-version", ANTHROPIC_VERSION);
    }
    if key.trim().is_empty() {
        request
    } else {
        request.bearer_auth(key)
    }
}

/// More than any answer or model list, and little enough to hold in memory.
const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

async fn read_json(request: reqwest::RequestBuilder) -> Result<Value, String> {
    let mut response = request.send().await.map_err(|error| error.to_string())?;
    let status = response.status();
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|error| error.to_string())? {
        if bytes.len() + chunk.len() > MAX_RESPONSE_BYTES {
            return Err(format!(
                "HTTP {status}: the answer is larger than {MAX_RESPONSE_BYTES} bytes"
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| {
        let body = String::from_utf8_lossy(&bytes);
        let snippet: String = body.trim().chars().take(180).collect();
        if snippet.is_empty() {
            format!("HTTP {status} with an empty body")
        } else {
            format!("HTTP {status}: {snippet}")
        }
    })?;
    if !status.is_success() {
        return Err(api_error(&value).unwrap_or_else(|| format!("HTTP {status}")));
    }
    Ok(value)
}

/// How much of a server's error text is kept: it is shown in the panel and saved with the run,
/// and a server may send megabytes.
const MAX_API_ERROR_CHARS: usize = 600;

fn api_error(value: &Value) -> Option<String> {
    let message = value["error"]["message"]
        .as_str()
        .or_else(|| value["error"].as_str())?;
    Some(match message.char_indices().nth(MAX_API_ERROR_CHARS) {
        Some((end, _)) => format!("{}...", &message[..end]),
        None => message.to_owned(),
    })
}

pub(crate) fn parse_openai(value: &Value) -> Result<ChatReply, String> {
    if let Some(message) = api_error(value) {
        return Err(message);
    }
    let message = &value["choices"][0]["message"];
    let text = message["content"].as_str().unwrap_or("").trim().to_owned();
    let calls = message["tool_calls"]
        .as_array()
        .map(|calls| {
            calls
                .iter()
                .filter_map(|call| {
                    let name = call["function"]["name"].as_str()?;
                    let arguments = call["function"]["arguments"].as_str().unwrap_or("{}");
                    Some(ToolCall {
                        id: call["id"].as_str().unwrap_or(name).to_owned(),
                        name: name.to_owned(),
                        arguments: arguments.to_owned(),
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if calls.is_empty() {
        if text.is_empty() {
            return Err("the model returned an empty answer".to_owned());
        }
        Ok(ChatReply::Text(text))
    } else {
        Ok(ChatReply::Tools { text, calls })
    }
}

pub(crate) fn parse_anthropic(value: &Value) -> Result<ChatReply, String> {
    if let Some(message) = api_error(value) {
        return Err(message);
    }
    let mut text = String::new();
    let mut calls = Vec::new();
    for block in value["content"].as_array().into_iter().flatten() {
        match block["type"].as_str() {
            Some("text") => {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(block["text"].as_str().unwrap_or(""));
            }
            Some("tool_use") => {
                let name = block["name"].as_str().unwrap_or("");
                if name.is_empty() {
                    continue;
                }
                let input = &block["input"];
                calls.push(ToolCall {
                    id: block["id"].as_str().unwrap_or(name).to_owned(),
                    name: name.to_owned(),
                    arguments: input.to_string(),
                });
            }
            _ => {}
        }
    }
    let text = text.trim().to_owned();
    if calls.is_empty() {
        if text.is_empty() {
            return Err("the model returned an empty answer".to_owned());
        }
        Ok(ChatReply::Text(text))
    } else {
        Ok(ChatReply::Tools { text, calls })
    }
}

fn model_names(value: &Value) -> Vec<String> {
    let list = value["models"]
        .as_array()
        .or_else(|| value["data"].as_array());
    list.map(|models| {
        models
            .iter()
            .filter_map(|model| {
                model["name"]
                    .as_str()
                    .or_else(|| model["id"].as_str())
                    .map(str::to_owned)
            })
            .collect()
    })
    .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_server_error_is_cut_and_a_short_one_kept() {
        let short = json!({ "error": { "message": "model not found" } });
        assert_eq!(api_error(&short).as_deref(), Some("model not found"));
        let long = json!({ "error": "é".repeat(MAX_API_ERROR_CHARS * 10) });
        let kept = api_error(&long).unwrap();
        assert_eq!(kept.chars().count(), MAX_API_ERROR_CHARS + 3);
        assert!(kept.ends_with("..."));
    }

    #[test]
    fn openai_text_and_tool_calls_parse() {
        let text = parse_openai(&json!({
            "choices": [{"message": {"content": " hello "}}]
        }))
        .unwrap();
        assert_eq!(text, ChatReply::Text("hello".to_owned()));
        let tools = parse_openai(&json!({
            "choices": [{"message": {
                "content": "",
                "tool_calls": [{
                    "id": "c1",
                    "function": {"name": "propose_message", "arguments": "{\"text\":\"hi\"}"}
                }]
            }}]
        }))
        .unwrap();
        assert_eq!(
            tools,
            ChatReply::Tools {
                text: String::new(),
                calls: vec![ToolCall {
                    id: "c1".to_owned(),
                    name: "propose_message".to_owned(),
                    arguments: "{\"text\":\"hi\"}".to_owned(),
                }],
            }
        );
    }

    #[test]
    fn anthropic_text_and_tool_use_parse() {
        let text = parse_anthropic(&json!({
            "content": [{"type": "text", "text": "done"}]
        }))
        .unwrap();
        assert_eq!(text, ChatReply::Text("done".to_owned()));
        let tools = parse_anthropic(&json!({
            "content": [
                {"type": "text", "text": "looking"},
                {"type": "tool_use", "id": "t1", "name": "list_chats", "input": {"limit": 1}}
            ]
        }))
        .unwrap();
        match tools {
            ChatReply::Tools { text, calls } => {
                assert_eq!(text, "looking");
                assert_eq!(calls[0].name, "list_chats");
                assert_eq!(calls[0].arguments, "{\"limit\":1}");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn model_lists_keep_ollama_names_and_openai_ids() {
        let ollama = model_names(&json!({
            "models": [{"name": "llama3.2:latest"}, {"name": "qwen2.5:7b"}]
        }));
        assert_eq!(ollama, ["llama3.2:latest", "qwen2.5:7b"]);
        let openai = model_names(&json!({"data": [{"id": "gpt-4o"}, {"id": "gpt-4o-mini"}]}));
        assert_eq!(openai, ["gpt-4o", "gpt-4o-mini"]);
        let many = model_names(&json!({
            "data": (0..12).map(|index| json!({"id": format!("m{index}")})).collect::<Vec<_>>()
        }));
        assert_eq!(many.len(), 12);
    }

    #[test]
    fn ollama_models_use_the_native_tags_path() {
        assert_eq!(
            models_url("http://127.0.0.1:11434/v1"),
            "http://127.0.0.1:11434/api/tags"
        );
        assert_eq!(
            chat_url("http://127.0.0.1:11434/v1"),
            "http://127.0.0.1:11434/v1/chat/completions"
        );
        assert_eq!(
            chat_url("http://mac-01.lan:11434"),
            "http://mac-01.lan:11434/v1/chat/completions"
        );
    }

    #[tokio::test]
    async fn an_endless_answer_is_not_collected() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let _ = stream.read(&mut [0; 4096]).await;
            let head = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n10000\r\n";
            stream.write_all(head.as_bytes()).await.unwrap();
            // Ends when the client hangs up.
            let chunk = [vec![b' '; 0x10000], b"\r\n10000\r\n".to_vec()].concat();
            let mut sent = 0;
            while stream.write_all(&chunk).await.is_ok() {
                sent += chunk.len();
            }
            sent
        });
        let request = reqwest::Client::new().get(format!("http://{address}/models"));
        let error = read_json(request).await.unwrap_err();
        assert!(error.contains("larger than"), "{error}");
        assert!(server.await.unwrap() < 4 * MAX_RESPONSE_BYTES);
    }

    #[test]
    fn same_origin_and_non_loopback_http_checks_work() {
        let a = reqwest::Url::parse("https://api.example.com/v1/chat/completions").unwrap();
        let same = reqwest::Url::parse("https://API.EXAMPLE.COM:443/v2/chat/completions").unwrap();
        let cross_host =
            reqwest::Url::parse("https://evil.example.com/v1/chat/completions").unwrap();
        let cross_scheme =
            reqwest::Url::parse("http://api.example.com/v1/chat/completions").unwrap();
        let cross_port = reqwest::Url::parse("https://api.example.com:8443/v1").unwrap();
        assert!(same_origin(&a, &same));
        assert!(!same_origin(&a, &cross_host));
        assert!(!same_origin(&a, &cross_scheme));
        assert!(!same_origin(&a, &cross_port));

        assert!(!is_non_loopback_http("https://api.example.com/v1"));
        assert!(!is_non_loopback_http("http://localhost:11434/v1"));
        assert!(!is_non_loopback_http("http://127.0.0.1:11434/v1"));
        assert!(!is_non_loopback_http("http://[::1]:11434/v1"));
        assert!(is_non_loopback_http("http://mac-01.lan:11434/v1"));
        assert!(is_non_loopback_http("http://192.168.1.50:8080/v1"));
        assert!(is_non_loopback_http("http://"));
    }

    #[test]
    fn an_address_without_a_host_gets_no_request() {
        // `http://` with the path of a request parses as the host `chat` or `models`.
        for incomplete in [
            "",
            "http://",
            "http:/",
            "https://",
            "https:",
            "localhost:11434",
            "api.example.com/v1",
        ] {
            let profile = openai_profile(incomplete);
            let error = endpoint(&profile).unwrap_err();
            assert!(error.contains("not complete"), "{incomplete}: {error}");
            assert!(models_endpoint(&profile).is_err(), "{incomplete}");
        }
        for complete in [
            "https://api.example.com/v1/",
            "http://127.0.0.1:11434",
            "http://[::1]:11434/v1",
        ] {
            let profile = openai_profile(complete);
            assert!(endpoint(&profile).is_ok(), "{complete}");
            assert!(models_endpoint(&profile).is_ok(), "{complete}");
        }
    }

    fn openai_profile(base_url: &str) -> AgentProfile {
        AgentProfile {
            id: "test".to_owned(),
            name: "Test".to_owned(),
            backend: AgentBackend::OpenAi {
                base_url: base_url.to_owned(),
                model: "test-model".to_owned(),
                api_key: "test-key".to_owned(),
            },
            ..AgentProfile::default()
        }
    }

    #[test]
    fn opencode_requests_send_stable_session_header_and_fallback() {
        let http_client = client(TURN_TIMEOUT, ANTHROPIC_URL).unwrap();
        let body = openai_body("sys", &[ChatMessage::user("hi")], &[]);
        for base_url in [
            "https://opencode.ai/zen/go/v1",
            "https://opencode.ai/inference/go/v1",
            "https://api.opencode.ai/v1",
        ] {
            let profile = openai_profile(base_url);
            let first = build_post_request(&http_client, &profile, &body, Some("session-123"))
                .unwrap()
                .build()
                .unwrap();
            let second = build_post_request(&http_client, &profile, &body, Some("session-123"))
                .unwrap()
                .build()
                .unwrap();
            assert_eq!(
                first.headers().get(OPENCODE_SESSION_HEADER).unwrap(),
                "session-123"
            );
            assert_eq!(
                second.headers().get(OPENCODE_SESSION_HEADER).unwrap(),
                "session-123"
            );
            assert_eq!(
                first.headers().get(reqwest::header::AUTHORIZATION).unwrap(),
                "Bearer test-key"
            );

            let fallback = build_post_request(&http_client, &profile, &body, None)
                .unwrap()
                .build()
                .unwrap();
            let fallback_id = fallback
                .headers()
                .get(OPENCODE_SESSION_HEADER)
                .unwrap()
                .to_str()
                .unwrap();
            assert!(!fallback_id.is_empty());

            let blank_fallback = build_post_request(&http_client, &profile, &body, Some("   "))
                .unwrap()
                .build()
                .unwrap();
            let blank_id = blank_fallback
                .headers()
                .get(OPENCODE_SESSION_HEADER)
                .unwrap()
                .to_str()
                .unwrap();
            assert!(!blank_id.is_empty());
        }
    }

    #[test]
    fn non_opencode_hosts_omit_opencode_session_header() {
        let http_client = client(TURN_TIMEOUT, ANTHROPIC_URL).unwrap();
        let body = openai_body("sys", &[ChatMessage::user("hi")], &[]);
        for base_url in [
            "https://api.openai.com/v1",
            "https://evil-opencode.ai/zen/go/v1",
            "https://opencode.ai.example.com/v1",
            "https://example.com/opencode.ai/zen/go/v1",
        ] {
            let profile = openai_profile(base_url);
            let request = build_post_request(&http_client, &profile, &body, Some("session-123"))
                .unwrap()
                .build()
                .unwrap();
            assert!(
                request.headers().get(OPENCODE_SESSION_HEADER).is_none(),
                "unexpected session header for {base_url}"
            );
        }
    }

    #[tokio::test]
    async fn chat_requests_send_rusty_teams_user_agent() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut raw = Vec::new();
            let mut chunk = [0u8; 1024];
            loop {
                let read = socket.read(&mut chunk).await.unwrap();
                if read == 0 {
                    break;
                }
                raw.extend_from_slice(&chunk[..read]);
                if raw.windows(4).any(|w| w == b"\r\n\r\n") || raw.len() >= 16_384 {
                    break;
                }
            }
            let raw = String::from_utf8_lossy(&raw).into_owned();
            let response_body = r#"{"choices":[{"message":{"content":"ok"}}]}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                response_body.len(),
                response_body
            );
            socket.write_all(response.as_bytes()).await.unwrap();
            raw
        });

        let profile = openai_profile(&format!("http://{addr}/v1"));
        let reply = next_turn(
            &profile,
            "sys",
            &[ChatMessage::user("hi")],
            &[],
            Some("session-123"),
        )
        .await
        .unwrap();
        assert_eq!(reply, ChatReply::Text("ok".to_owned()));

        let raw_request = server.await.unwrap().to_ascii_lowercase();
        let expected_ua = format!("user-agent: {}", USER_AGENT.to_ascii_lowercase());
        assert!(
            raw_request.contains(&expected_ua),
            "missing expected user-agent in:\n{raw_request}"
        );
        assert!(
            !raw_request.contains(OPENCODE_SESSION_HEADER),
            "unexpected opencode session header on localhost:\n{raw_request}"
        );
    }
}
