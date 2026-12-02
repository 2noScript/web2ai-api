use std::cell::Cell;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use serde_json::{json, Map, Value};
use tokio::sync::{mpsc, OwnedMutexGuard};
use tokio_stream::wrappers::ReceiverStream;

use crate::db::{Database, Profile};
use crate::http_client::build_browser_client;
use crate::load_balancer::{LoadBalancerError, ProfileLoadBalancer};
use crate::openai::{ChatCompletionRequest, ChatCompletionResponse, ResponseFormat};
use crate::providers::{
    Provider, ProviderCredentials, ProviderError, ProviderRegistry, ProviderStream, RateLimitScope,
    StreamEvent,
};
use crate::session::{
    append_assistant_message, extract_images, extract_text, format_prompt_with_history,
    sync_and_get_history, ImageAttachment,
};
use crate::structured_output::{
    build_json_prompt, build_json_retry_prompt, repair_and_validate_json, StructuredOutputError,
};

const MAX_PROVIDER_ATTEMPTS: usize = 4;

tokio::task_local! {
    // Scoped by the HTTP handler; never shared across concurrent requests or sessions.
    pub(crate) static TOOL_ADAPTER_RETRIES: Cell<u32>;
}

#[derive(Debug)]
pub struct ChatServiceError {
    pub status: u16,
    pub message: String,
    pub err_type: String,
    pub code: String,
    pub param: Option<String>,
    pub retry_after: Option<Duration>,
}

impl From<crate::tool_calling::ToolError> for ChatServiceError {
    fn from(error: crate::tool_calling::ToolError) -> Self {
        let mut result = Self::new(
            400,
            error.message,
            "invalid_request_error",
            "invalid_tool_request",
        );
        result.param = Some(error.param);
        result
    }
}

impl ChatServiceError {
    pub fn new(status: u16, message: impl Into<String>, err_type: &str, code: &str) -> Self {
        Self {
            status,
            message: message.into(),
            err_type: err_type.to_string(),
            code: code.to_string(),
            param: None,
            retry_after: None,
        }
    }

    fn rate_limited(wait: Duration) -> Self {
        let mut error = Self::new(
            429,
            "Upstream rate limit. Retry after the cooldown.",
            "rate_limit_error",
            "rate_limit_exceeded",
        );
        error.retry_after = Some(wait);
        error
    }

    fn needs_reauth() -> Self {
        Self::new(
            503,
            "Upstream credentials need to be updated.",
            "authentication_error",
            "profile_needs_reauth",
        )
    }

    fn forbidden() -> Self {
        Self::new(
            403,
            "Upstream refused access.",
            "permission_error",
            "upstream_forbidden",
        )
    }

    pub fn to_json(&self) -> Value {
        json!({
            "error": {
                "message": self.message,
                "type": self.err_type,
                "code": self.code,
                "param": self.param,
            }
        })
    }
}

fn selection_error(
    error: LoadBalancerError,
    previous: Option<ChatServiceError>,
) -> ChatServiceError {
    match error {
        LoadBalancerError::RateLimited(wait) => ChatServiceError::rate_limited(wait),
        LoadBalancerError::NeedsReauth => previous.unwrap_or_else(ChatServiceError::needs_reauth),
        LoadBalancerError::CoolingDown => previous.unwrap_or_else(|| {
            ChatServiceError::new(
                503,
                error.to_string(),
                "server_error",
                "profiles_cooling_down",
            )
        }),
        LoadBalancerError::NoActiveProfile(_) => previous.unwrap_or_else(|| {
            ChatServiceError::new(
                503,
                error.to_string(),
                "authentication_error",
                "no_active_profile",
            )
        }),
        LoadBalancerError::Db(_) => ChatServiceError::new(
            500,
            error.to_string(),
            "server_error",
            "load_balancer_error",
        ),
    }
}

async fn record_profile_error(
    load_balancer: &ProfileLoadBalancer,
    db: &Database,
    provider: &dyn Provider,
    profile: &Profile,
    session_data: &mut Map<String, Value>,
    error: &ProviderError,
) -> Option<ChatServiceError> {
    if error.is_forbidden() || matches!(error, ProviderError::SessionExpired) {
        return None;
    }

    let result = if error.is_rate_limited() {
        let wait = load_balancer.handle_rate_limit(
            provider.id(),
            &profile.id,
            error.rate_limit_scope(),
            error.retry_after(),
        );
        ChatServiceError::rate_limited(wait)
    } else {
        let policy = provider.error_policy();
        let message = error.to_string();
        let credentials_expired = matches!(
            error,
            ProviderError::CredentialsExpired | ProviderError::Upstream { status: 401, .. }
        ) || matches!(error, ProviderError::Other(_))
            && ProfileLoadBalancer::is_auth_failure_for(policy, &message);
        if credentials_expired {
            if let Err(error) =
                db.mark_profile_needs_reauth(&profile.id, &profile.credential_version)
            {
                return Some(ChatServiceError::new(
                    500,
                    error.to_string(),
                    "server_error",
                    "db_error",
                ));
            }
            ChatServiceError::needs_reauth()
        } else if matches!(error, ProviderError::Other(_))
            && policy
                .cooldown_keywords
                .iter()
                .any(|keyword| message.to_ascii_lowercase().contains(keyword))
        {
            load_balancer.cool_down_profile(&profile.id);
            ChatServiceError::new(502, message, "server_error", "upstream_error")
        } else {
            return None;
        }
    };

    if !error.is_rate_limited() || error.rate_limit_scope() == RateLimitScope::Profile {
        session_data.remove("profile_id");
        clear_provider_session(provider.id(), session_data);
        provider.invalidate_profile(&profile.id).await;
    }
    Some(result)
}

fn stop_failover(upstream_error: &ProviderError, error: &ChatServiceError) -> bool {
    error.status == 500
        || (upstream_error.is_rate_limited()
            && upstream_error.rate_limit_scope() == RateLimitScope::Provider)
}

fn remember_profile_error(last: &mut Option<ChatServiceError>, error: ChatServiceError) {
    match (
        last.as_ref().and_then(|previous| previous.retry_after),
        error.retry_after,
    ) {
        (Some(previous), Some(current)) if previous > current => *last = Some(error),
        (Some(_), _) => {}
        (None, _) => *last = Some(error),
    }
}

fn consume_attempt(remaining: &mut usize) -> bool {
    if let Some(next) = remaining.checked_sub(1) {
        *remaining = next;
        true
    } else {
        false
    }
}

fn attempt_limit_error(previous: Option<ChatServiceError>) -> ChatServiceError {
    previous.unwrap_or_else(|| {
        ChatServiceError::new(
            503,
            "Upstream attempt limit reached.",
            "server_error",
            "upstream_attempt_limit",
        )
    })
}

fn upstream_error(error: ProviderError) -> ChatServiceError {
    if error.is_forbidden() {
        return ChatServiceError::forbidden();
    }
    if matches!(error, ProviderError::SessionExpired) {
        return ChatServiceError::new(
            502,
            error.to_string(),
            "server_error",
            "upstream_session_invalid",
        );
    }
    let status = match &error {
        ProviderError::MissingCredentials(_) => 503,
        ProviderError::Upstream { status, .. } if *status >= 400 && *status <= 599 => *status,
        _ => 502,
    };
    ChatServiceError::new(status, error.to_string(), "server_error", "upstream_error")
}

enum JsonCorrectionError {
    Upstream(ProviderError, StructuredOutputError),
    Invalid(StructuredOutputError),
    AttemptLimit,
}

impl JsonCorrectionError {
    fn into_service_error(self) -> ChatServiceError {
        match self {
            Self::Upstream(error, _) if error.is_forbidden() => ChatServiceError::forbidden(),
            Self::Upstream(error, first) => ChatServiceError::new(
                502,
                format!(
                    "JSON validation failed ({}) and retry errored: {error}",
                    first.message
                ),
                "server_error",
                first.code,
            ),
            Self::Invalid(error) => {
                ChatServiceError::new(502, error.message, "server_error", error.code)
            }
            Self::AttemptLimit => attempt_limit_error(None),
        }
    }
}

async fn validate_json_reply(
    provider: &dyn Provider,
    credentials: &ProviderCredentials,
    request: &ChatCompletionRequest,
    session_data: &mut Map<String, Value>,
    attachments: &[ImageAttachment],
    format: &ResponseFormat,
    raw: &str,
    remaining_attempts: &mut usize,
) -> Result<(String, Option<ChatCompletionResponse>), JsonCorrectionError> {
    let first_error = match repair_and_validate_json(raw, format) {
        Ok(clean) => return Ok((clean, None)),
        Err(error) => error,
    };
    if !consume_attempt(remaining_attempts) {
        return Err(JsonCorrectionError::AttemptLimit);
    }
    let mut retry_request = request.clone();
    retry_request.stream = false;
    if let Some(last) = retry_request.messages.last_mut() {
        last.content = Some(Value::String(build_json_retry_prompt(
            format,
            raw,
            &first_error.message,
        )));
    }
    let reply = provider
        .chat_completions(credentials, &retry_request, session_data, attachments)
        .await
        .map_err(|error| JsonCorrectionError::Upstream(error, first_error))?;
    let clean = repair_and_validate_json(
        reply
            .choices
            .first()
            .and_then(|choice| choice.message.content.as_deref())
            .unwrap_or_default(),
        format,
    )
    .map_err(JsonCorrectionError::Invalid)?;
    Ok((clean, Some(reply)))
}

fn bind_profile_session(
    provider_id: &str,
    session_data: &mut Map<String, Value>,
    profile: &Profile,
    sticky_profile: bool,
) {
    let saved_version = session_data
        .get("credential_version")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !sticky_profile || saved_version != profile.credential_version {
        clear_provider_session(provider_id, session_data);
    }
    session_data.insert(
        "credential_version".into(),
        Value::String(profile.credential_version.clone()),
    );
}

fn has_provider_session(provider_name: &str, session_data: &Map<String, Value>) -> bool {
    match provider_name {
        "gemini" => {
            let cid = session_data
                .get("gemini_cid")
                .and_then(|v| v.as_str())
                .map(|s| !s.is_empty())
                .unwrap_or(false);
            let meta = session_data
                .get("gemini_metadata")
                .and_then(|v| v.as_array())
                .and_then(|a| a.first())
                .and_then(|v| v.as_str())
                .map(|s| !s.is_empty())
                .unwrap_or(false);
            cid || meta
        }
        "deepseek" => {
            let sid = session_data
                .get("deepseek_chat_session_id")
                .and_then(|v| v.as_str())
                .map(|s| !s.is_empty())
                .unwrap_or(false);
            let force_virtual = session_data
                .get("deepseek_force_virtual")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            sid && !force_virtual
        }
        "metaai" => session_data
            .get("metaai_conversation_id")
            .and_then(|v| v.as_str())
            .map(|s| !s.is_empty())
            .unwrap_or(false),
        _ => false,
    }
}

fn clear_provider_session(provider_name: &str, session_data: &mut Map<String, Value>) {
    match provider_name {
        "deepseek" => {
            session_data.remove("deepseek_chat_session_id");
            session_data.remove("deepseek_parent_message_id");
        }
        "gemini" => {
            session_data.remove("gemini_cid");
            session_data.remove("gemini_rid");
            session_data.remove("gemini_rcid");
            session_data.remove("gemini_metadata");
        }
        "metaai" => {
            session_data.remove("metaai_conversation_id");
        }
        _ => {}
    }
}

pub fn make_stream_chunk(
    model: &str,
    content: Option<&str>,
    reasoning_content: Option<&str>,
    response_id: &str,
    is_first: bool,
    is_final: bool,
) -> String {
    let mut delta = Map::new();
    if is_first {
        delta.insert("role".to_string(), Value::String("assistant".to_string()));
    }
    if let Some(c) = content {
        if !c.is_empty() {
            delta.insert("content".to_string(), Value::String(c.to_string()));
        }
    }
    if let Some(r) = reasoning_content {
        if !r.is_empty() {
            delta.insert(
                "reasoning_content".to_string(),
                Value::String(r.to_string()),
            );
        }
    }

    let finish_reason = if is_final {
        Value::String("stop".to_string())
    } else {
        Value::Null
    };

    let chunk = json!({
        "id": response_id,
        "object": "chat.completion.chunk",
        "created": chrono::Utc::now().timestamp(),
        "model": model,
        "choices": [{
            "index": 0,
            "delta": Value::Object(delta),
            "finish_reason": finish_reason,
        }]
    });
    format!("data: {chunk}\n\n")
}

pub fn make_error_chunk(msg: &str, err_type: &str, code: &str) -> String {
    let data = json!({
        "error": {
            "message": msg,
            "type": err_type,
            "code": code,
        }
    });
    format!("data: {data}\n\n")
}

pub const STREAM_END: &str = "data: [DONE]\n\n";

pub async fn execute_chat(
    db: Arc<Database>,
    registry: Arc<ProviderRegistry>,
    load_balancer: Arc<ProfileLoadBalancer>,
    provider_id: &str,
    request: &ChatCompletionRequest,
    session_data: &mut Map<String, Value>,
) -> Result<ChatCompletionResponse, ChatServiceError> {
    crate::tool_calling::validate_request(request).map_err(ChatServiceError::from)?;
    let tool_mode = crate::tool_calling::enabled(request, session_data);
    let response_format = request.parse_response_format().map_err(|msg| {
        ChatServiceError::new(400, msg, "invalid_request_error", "invalid_response_format")
    })?;
    let json_format = response_format.as_ref().filter(|f| f.is_json_mode());
    if tool_mode && json_format.is_some() {
        return Err(crate::tool_calling::ToolError {
            param: "response_format".into(),
            message: "JSON response_format with a tool transcript is not supported.".into(),
        }
        .into());
    }

    let provider = registry.get(provider_id).ok_or_else(|| {
        ChatServiceError::new(
            404,
            format!("Unknown provider '{provider_id}'"),
            "invalid_request_error",
            "unknown_provider",
        )
    })?;

    let active_profiles = load_balancer
        .get_active_profiles(&db, provider_id)
        .map_err(|error| selection_error(error, None))?;
    if active_profiles.is_empty() {
        return Err(ChatServiceError::new(
            503,
            format!("No active profile available for provider '{provider_id}'."),
            "authentication_error",
            "no_active_profile",
        ));
    }
    let max_profile_attempts = active_profiles.len().max(1);

    let last_content = request.messages.last().and_then(|m| m.content.as_ref());
    let raw_prompt = extract_text(last_content);
    let http_client = build_browser_client()
        .map_err(|e| ChatServiceError::new(500, e.to_string(), "server_error", "http_init"))?;
    let attachments = extract_images(&http_client, last_content).await;

    let tool_history = if tool_mode {
        let history = crate::session::sync_full_history(&request.messages, session_data);
        crate::tool_calling::validate_history(&history).map_err(ChatServiceError::from)?;
        Some(history)
    } else {
        None
    };
    let history = if tool_mode {
        Vec::new()
    } else {
        sync_and_get_history(&request.messages, session_data)
    };
    let mut last_err: Option<ChatServiceError> = None;
    let mut remaining_attempts = MAX_PROVIDER_ATTEMPTS;
    let mut attempted_profiles: Vec<String> = Vec::with_capacity(max_profile_attempts);

    'profiles: for _p_attempt in 0..max_profile_attempts {
        if remaining_attempts == 0 {
            return Err(attempt_limit_error(last_err));
        }
        let (profile, reused_session_account) = match load_balancer.select_profile_excluding(
            &db,
            provider_id,
            Some(session_data),
            &attempted_profiles,
        ) {
            Ok(res) => res,
            Err(error) => return Err(selection_error(error, last_err)),
        };

        bind_profile_session(provider_id, session_data, &profile, reused_session_account);

        let _ = db.record_profile_request(&profile.id);

        let creds = ProviderCredentials {
            profile_id: Some(profile.id.clone()),
            token: profile.token.clone(),
            cookie: profile.cookie.clone(),
        };

        for attempt in 0..2 {
            // Tool prompts contain the complete transcript; isolate upstream sessions from transport contracts.
            if tool_mode {
                clear_provider_session(provider_id, session_data);
            }
            let has_sess = has_provider_session(provider_id, session_data) && attempt == 0;
            let base_prompt = if let Some(history) = &tool_history {
                crate::tool_calling::build_prompt(request, history)
            } else if has_sess {
                raw_prompt.clone()
            } else {
                format_prompt_with_history(&history, &raw_prompt)
            };
            let effective_prompt = match json_format {
                Some(fmt) => build_json_prompt(&base_prompt, fmt),
                None => base_prompt,
            };

            let mut eff_req = request.clone();
            eff_req.stream = false;
            if let Some(last) = eff_req.messages.last_mut() {
                last.content = Some(Value::String(effective_prompt.clone()));
            }

            if !consume_attempt(&mut remaining_attempts) {
                return Err(attempt_limit_error(last_err));
            }
            match provider
                .chat_completions(&creds, &eff_req, session_data, &attachments)
                .await
            {
                Ok(mut resp) => {
                    if tool_mode {
                        let raw = resp
                            .choices
                            .first()
                            .and_then(|c| c.message.content.as_deref())
                            .unwrap_or("");
                        let message = match crate::tool_calling::parse_response(request, &resp) {
                            Ok(message) => message,
                            Err(error) => {
                                let _ = TOOL_ADAPTER_RETRIES
                                    .try_with(|count| count.set(count.get() + 1));
                                let mut retry_req = eff_req.clone();
                                retry_req.messages.last_mut().unwrap().content =
                                    Some(Value::String(crate::tool_calling::retry_prompt(
                                        &effective_prompt,
                                        raw,
                                        &error,
                                    )));
                                if !consume_attempt(&mut remaining_attempts) {
                                    return Err(attempt_limit_error(last_err));
                                }
                                let retry = match provider
                                    .chat_completions(
                                        &creds,
                                        &retry_req,
                                        session_data,
                                        &attachments,
                                    )
                                    .await
                                {
                                    Ok(response) => response,
                                    Err(e) => {
                                        if let Some(error) = record_profile_error(
                                            &load_balancer,
                                            &db,
                                            provider.as_ref(),
                                            &profile,
                                            session_data,
                                            &e,
                                        )
                                        .await
                                        {
                                            if stop_failover(&e, &error) {
                                                return Err(error);
                                            }
                                            remember_profile_error(&mut last_err, error);
                                            attempted_profiles.push(profile.id.clone());
                                            continue 'profiles;
                                        }
                                        if e.is_forbidden() {
                                            return Err(ChatServiceError::forbidden());
                                        }
                                        return Err(ChatServiceError::new(
                                            502,
                                            format!("Tool validation retry failed: {e}"),
                                            "server_error",
                                            "invalid_tool_output",
                                        ));
                                    }
                                };
                                let message = crate::tool_calling::parse_response(request, &retry)
                                    .map_err(|e| {
                                        ChatServiceError::new(
                                            502,
                                            e,
                                            "server_error",
                                            "invalid_tool_output",
                                        )
                                    })?;
                                resp = retry;
                                message
                            }
                        };
                        let first = resp.choices.first_mut().ok_or_else(|| {
                            ChatServiceError::new(
                                502,
                                "Missing upstream choice",
                                "server_error",
                                "invalid_tool_output",
                            )
                        })?;
                        first.finish_reason = if message.tool_calls.is_some() {
                            "tool_calls"
                        } else {
                            "stop"
                        }
                        .into();
                        first.message = message;
                        crate::session::append_response(session_data, &first.message);
                        clear_provider_session(provider_id, session_data);
                        load_balancer.record_success(provider_id, &profile.id);
                        return Ok(resp);
                    }
                    if let Some(fmt) = json_format {
                        let raw = resp
                            .choices
                            .first()
                            .and_then(|choice| choice.message.content.as_deref())
                            .unwrap_or_default();
                        match validate_json_reply(
                            provider.as_ref(),
                            &creds,
                            request,
                            session_data,
                            &attachments,
                            fmt,
                            raw,
                            &mut remaining_attempts,
                        )
                        .await
                        {
                            Ok((clean, corrected)) => {
                                if let Some(corrected) = corrected {
                                    resp = corrected;
                                }
                                if let Some(first) = resp.choices.first_mut() {
                                    first.message.content = Some(clean);
                                }
                            }
                            Err(JsonCorrectionError::Upstream(error, first_error)) => {
                                if let Some(result) = record_profile_error(
                                    &load_balancer,
                                    &db,
                                    provider.as_ref(),
                                    &profile,
                                    session_data,
                                    &error,
                                )
                                .await
                                {
                                    if stop_failover(&error, &result) {
                                        return Err(result);
                                    }
                                    remember_profile_error(&mut last_err, result);
                                    attempted_profiles.push(profile.id.clone());
                                    continue 'profiles;
                                }
                                if has_sess && matches!(error, ProviderError::SessionExpired) {
                                    clear_provider_session(provider_id, session_data);
                                    continue;
                                }
                                return Err(JsonCorrectionError::Upstream(error, first_error)
                                    .into_service_error());
                            }
                            Err(JsonCorrectionError::AttemptLimit) => {
                                return Err(attempt_limit_error(last_err))
                            }
                            Err(error) => return Err(error.into_service_error()),
                        }
                    }

                    if let Some(choice) = resp.choices.first() {
                        append_assistant_message(
                            session_data,
                            choice.message.content.as_deref().unwrap_or(""),
                        );
                    }
                    load_balancer.record_success(provider_id, &profile.id);
                    return Ok(resp);
                }
                Err(err) => {
                    if let Some(error) = record_profile_error(
                        &load_balancer,
                        &db,
                        provider.as_ref(),
                        &profile,
                        session_data,
                        &err,
                    )
                    .await
                    {
                        if stop_failover(&err, &error) {
                            return Err(error);
                        }
                        remember_profile_error(&mut last_err, error);
                        attempted_profiles.push(profile.id.clone());
                        continue 'profiles;
                    }
                    if has_sess && matches!(err, ProviderError::SessionExpired) {
                        clear_provider_session(provider_id, session_data);
                        continue;
                    }
                    return Err(upstream_error(err));
                }
            }
        }
    }

    Err(last_err.unwrap_or_else(|| {
        ChatServiceError::new(
            503,
            format!("All active profiles failed for '{provider_id}'."),
            "server_error",
            "no_active_profile",
        )
    }))
}

enum StreamStart {
    Visible(ProviderStream),
    Buffered(Vec<StreamEvent>),
}

async fn start_stream(
    provider: &dyn Provider,
    credentials: &ProviderCredentials,
    request: &ChatCompletionRequest,
    session_data: &Map<String, Value>,
    attachments: &[ImageAttachment],
    buffer_json: bool,
) -> Result<StreamStart, ProviderError> {
    let mut stream = provider
        .chat_completions_stream(credentials, request, session_data, attachments)
        .await?;
    let mut prefix = Vec::new();
    while let Some(item) = stream.next().await {
        let event = item?;
        let visible = match &event {
            StreamEvent::Content(text) => !buffer_json && !text.is_empty(),
            StreamEvent::Reasoning(text) => !text.is_empty(),
            StreamEvent::SessionMeta(_) => false,
        };
        prefix.push(event);
        if visible {
            let replay = futures::stream::iter(prefix.into_iter().map(Ok));
            return Ok(StreamStart::Visible(Box::pin(replay.chain(stream))));
        }
    }
    Ok(StreamStart::Buffered(prefix))
}

fn discard_failed_stream(
    db: &Database,
    provider: &str,
    session_id: &str,
    owner: Option<&str>,
    session_data: &mut Map<String, Value>,
    completed_history: Option<Value>,
) {
    clear_provider_session(provider, session_data);
    if let Some(history) = completed_history {
        session_data.insert("history".into(), history);
        let _ = db.save_session_data(session_id, session_data, owner);
    }
}

pub async fn execute_stream(
    db: Arc<Database>,
    registry: Arc<ProviderRegistry>,
    load_balancer: Arc<ProfileLoadBalancer>,
    provider_id: String,
    request: ChatCompletionRequest,
    session_id: String,
    api_key_hash: Option<String>,
    mut session_data: Map<String, Value>,
    session_guard: Arc<OwnedMutexGuard<()>>,
) -> Result<ReceiverStream<String>, ChatServiceError> {
    crate::tool_calling::validate_request(&request).map_err(ChatServiceError::from)?;
    if crate::tool_calling::enabled(&request, &session_data) {
        // Finish validation before opening SSE: failures remain normal OpenAI HTTP errors.
        let response = execute_chat(
            db.clone(),
            registry,
            load_balancer,
            &provider_id,
            &request,
            &mut session_data,
        )
        .await?;
        db.save_session_data(&session_id, &session_data, api_key_hash.as_deref())
            .map_err(|e| ChatServiceError::new(500, e.to_string(), "server_error", "db_error"))?;
        let chunks = tool_response_chunks(&response);
        let (tx, rx) = mpsc::channel(64);
        tokio::spawn(async move {
            for chunk in chunks {
                if tx.send(chunk).await.is_err() {
                    break;
                }
            }
        });
        return Ok(ReceiverStream::new(rx));
    }
    let json_format = request
        .parse_response_format()
        .map_err(|msg| {
            ChatServiceError::new(400, msg, "invalid_request_error", "invalid_response_format")
        })?
        .filter(|format| format.is_json_mode());

    let provider = registry.get(&provider_id).ok_or_else(|| {
        ChatServiceError::new(
            404,
            format!("Unknown provider '{provider_id}'"),
            "invalid_request_error",
            "unknown_provider",
        )
    })?;

    let active_profiles = load_balancer
        .get_active_profiles(&db, &provider_id)
        .map_err(|error| selection_error(error, None))?;
    if active_profiles.is_empty() {
        return Err(ChatServiceError::new(
            503,
            format!("No active profile available for provider '{provider_id}'."),
            "authentication_error",
            "no_active_profile",
        ));
    }

    let last_content = request.messages.last().and_then(|m| m.content.as_ref());
    let raw_prompt = extract_text(last_content);
    let http_client = build_browser_client()
        .map_err(|e| ChatServiceError::new(500, e.to_string(), "server_error", "http_init"))?;
    let attachments = extract_images(&http_client, last_content).await;
    let completed_history = session_data.get("history").cloned();
    let history = sync_and_get_history(&request.messages, &mut session_data);

    let max_profile_attempts = active_profiles.len().max(1);
    let mut attempted_profiles: Vec<String> = Vec::with_capacity(max_profile_attempts);
    let mut selected = None;
    let mut last_stream_err: Option<ChatServiceError> = None;
    let mut remaining_attempts = MAX_PROVIDER_ATTEMPTS;

    for _p_attempt in 0..max_profile_attempts {
        if remaining_attempts == 0 {
            return Err(attempt_limit_error(last_stream_err));
        }
        let (profile, reused_session_account) = match load_balancer.select_profile_excluding(
            &db,
            &provider_id,
            Some(&mut session_data),
            &attempted_profiles,
        ) {
            Ok(selected) => selected,
            Err(error) => return Err(selection_error(error, last_stream_err)),
        };

        bind_profile_session(
            &provider_id,
            &mut session_data,
            &profile,
            reused_session_account,
        );

        let _ = db.record_profile_request(&profile.id);

        let creds = ProviderCredentials {
            profile_id: Some(profile.id.clone()),
            token: profile.token.clone(),
            cookie: profile.cookie.clone(),
        };

        let candidate = loop {
            if !consume_attempt(&mut remaining_attempts) {
                return Err(attempt_limit_error(last_stream_err));
            }
            let has_sess = has_provider_session(&provider_id, &session_data);
            let base_prompt = if has_sess {
                raw_prompt.clone()
            } else {
                format_prompt_with_history(&history, &raw_prompt)
            };
            let effective_prompt = match json_format.as_ref() {
                Some(fmt) => build_json_prompt(&base_prompt, fmt),
                None => base_prompt,
            };

            let mut eff_req = request.clone();
            if let Some(last) = eff_req.messages.last_mut() {
                last.content = Some(Value::String(effective_prompt));
            }

            let result = match start_stream(
                provider.as_ref(),
                &creds,
                &eff_req,
                &session_data,
                &attachments,
                json_format.is_some(),
            )
            .await
            {
                Ok(StreamStart::Visible(stream)) => Ok((stream, true)),
                Ok(StreamStart::Buffered(prefix)) => {
                    if let Some(format) = &json_format {
                        let mut raw = String::new();
                        let mut candidate_session = session_data.clone();
                        for event in prefix {
                            match event {
                                StreamEvent::Content(text) => raw.push_str(&text),
                                StreamEvent::SessionMeta(meta) => candidate_session.extend(meta),
                                StreamEvent::Reasoning(_) => {}
                            }
                        }
                        match validate_json_reply(
                            provider.as_ref(),
                            &creds,
                            &request,
                            &mut candidate_session,
                            &attachments,
                            format,
                            &raw,
                            &mut remaining_attempts,
                        )
                        .await
                        {
                            Ok((clean, _)) => {
                                session_data = candidate_session;
                                let stream: ProviderStream = Box::pin(futures::stream::iter([Ok(
                                    StreamEvent::Content(clean),
                                )]));
                                Ok((stream, false))
                            }
                            Err(JsonCorrectionError::Upstream(error, _)) => Err(error),
                            Err(JsonCorrectionError::AttemptLimit) => {
                                return Err(attempt_limit_error(last_stream_err))
                            }
                            Err(error) => return Err(error.into_service_error()),
                        }
                    } else {
                        let stream: ProviderStream =
                            Box::pin(futures::stream::iter(prefix.into_iter().map(Ok)));
                        Ok((stream, false))
                    }
                }
                Err(error) => Err(error),
            };
            if has_sess && matches!(result, Err(ProviderError::SessionExpired)) {
                clear_provider_session(&provider_id, &mut session_data);
                continue;
            }
            break result;
        };

        match candidate {
            Ok((stream, visible)) => {
                selected = Some((profile, creds, stream, visible));
                break;
            }
            Err(e) => {
                if let Some(error) = record_profile_error(
                    &load_balancer,
                    &db,
                    provider.as_ref(),
                    &profile,
                    &mut session_data,
                    &e,
                )
                .await
                {
                    if stop_failover(&e, &error) {
                        return Err(error);
                    }
                    remember_profile_error(&mut last_stream_err, error);
                    attempted_profiles.push(profile.id.clone());
                    continue;
                }
                return Err(upstream_error(e));
            }
        }
    }

    let (profile, credentials, mut provider_stream, visible) = selected.ok_or_else(|| {
        last_stream_err.unwrap_or_else(|| {
            ChatServiceError::new(
                503,
                "All profiles failed for streaming request",
                "server_error",
                "all_profiles_failed",
            )
        })
    })?;
    let pending_json = json_format.filter(|_| visible);
    let (tx, rx) = mpsc::channel::<String>(64);
    let model_name = request.model.clone();

    tokio::spawn(async move {
        let resp_id = format!("chatcmpl-{}", uuid::Uuid::new_v4().simple());
        let mut is_first = true;
        let mut accumulated = String::new();
        let _session_guard = session_guard;
        let buffer_for_json = pending_json.is_some();

        while let Some(item) = provider_stream.next().await {
            match item {
                Ok(StreamEvent::Content(delta)) => {
                    if delta.is_empty() {
                        continue;
                    }
                    accumulated.push_str(&delta);
                    if !buffer_for_json {
                        let sse = make_stream_chunk(
                            &model_name,
                            Some(&delta),
                            None,
                            &resp_id,
                            is_first,
                            false,
                        );
                        is_first = false;
                        if tx.send(sse).await.is_err() {
                            return;
                        }
                    }
                }
                Ok(StreamEvent::Reasoning(delta)) => {
                    if delta.is_empty() {
                        continue;
                    }
                    let sse = make_stream_chunk(
                        &model_name,
                        None,
                        Some(&delta),
                        &resp_id,
                        is_first,
                        false,
                    );
                    is_first = false;
                    if tx.send(sse).await.is_err() {
                        return;
                    }
                }
                Ok(StreamEvent::SessionMeta(meta)) => {
                    for (k, v) in meta {
                        session_data.insert(k, v);
                    }
                }
                Err(e) => {
                    let error = record_profile_error(
                        &load_balancer,
                        &db,
                        provider.as_ref(),
                        &profile,
                        &mut session_data,
                        &e,
                    )
                    .await
                    .unwrap_or_else(|| upstream_error(e));
                    discard_failed_stream(
                        &db,
                        &provider_id,
                        &session_id,
                        api_key_hash.as_deref(),
                        &mut session_data,
                        completed_history,
                    );
                    let _ = tx
                        .send(make_error_chunk(
                            &error.message,
                            &error.err_type,
                            &error.code,
                        ))
                        .await;
                    let _ = tx.send(STREAM_END.to_string()).await;
                    return;
                }
            }
        }

        if let Some(ref format) = pending_json {
            let clean_result = validate_json_reply(
                provider.as_ref(),
                &credentials,
                &request,
                &mut session_data,
                &attachments,
                format,
                &accumulated,
                &mut remaining_attempts,
            )
            .await;
            match clean_result {
                Ok((clean_json, _)) => {
                    accumulated = clean_json;
                    let sse = make_stream_chunk(
                        &model_name,
                        Some(&accumulated),
                        None,
                        &resp_id,
                        is_first,
                        false,
                    );
                    if tx.send(sse).await.is_err() {
                        return;
                    }
                }
                Err(error) => {
                    let profile_error =
                        if let JsonCorrectionError::Upstream(ref upstream, _) = error {
                            record_profile_error(
                                &load_balancer,
                                &db,
                                provider.as_ref(),
                                &profile,
                                &mut session_data,
                                upstream,
                            )
                            .await
                        } else {
                            None
                        };
                    discard_failed_stream(
                        &db,
                        &provider_id,
                        &session_id,
                        api_key_hash.as_deref(),
                        &mut session_data,
                        completed_history,
                    );
                    let error = profile_error.unwrap_or_else(|| error.into_service_error());
                    let _ = tx
                        .send(make_error_chunk(
                            &error.message,
                            &error.err_type,
                            &error.code,
                        ))
                        .await;
                    let _ = tx.send(STREAM_END.to_string()).await;
                    return;
                }
            }
        }

        if tx.is_closed() {
            return;
        }
        append_assistant_message(&mut session_data, &accumulated);
        if let Err(error) =
            db.save_session_data(&session_id, &session_data, api_key_hash.as_deref())
        {
            let _ = tx
                .send(make_error_chunk(
                    &error.to_string(),
                    "server_error",
                    "db_error",
                ))
                .await;
            let _ = tx.send(STREAM_END.to_string()).await;
            return;
        }
        let _ = tx
            .send(make_stream_chunk(
                &model_name,
                None,
                None,
                &resp_id,
                false,
                true,
            ))
            .await;
        let _ = tx.send(STREAM_END.to_string()).await;

        load_balancer.record_success(&provider_id, &profile.id);
    });

    Ok(ReceiverStream::new(rx))
}

/// Buffered tool SSE shares the same validated result as non-stream responses.
pub fn tool_response_chunks(response: &ChatCompletionResponse) -> Vec<String> {
    let mut chunks = Vec::new();
    let chunk = |delta: Value, finish: Option<&str>| {
        format!(
            "data: {}\n\n",
            json!({
                "id": response.id, "object": "chat.completion.chunk", "created": response.created,
                "model": response.model, "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]
            })
        )
    };
    chunks.push(chunk(json!({"role": "assistant", "content": null}), None));
    if let Some(choice) = response.choices.first() {
        if let Some(calls) = &choice.message.tool_calls {
            for (index, call) in calls.iter().enumerate() {
                chunks.push(chunk(json!({"tool_calls": [{"index": index, "id": call.id, "type": "function", "function": {"name": call.function.name, "arguments": ""}}]}), None));
                // Unicode-aware boundaries; escaping is handled by the JSON serializer.
                let chars: Vec<char> = call.function.arguments.chars().collect();
                for part in chars.chunks(64) {
                    let arguments: String = part.iter().collect();
                    chunks.push(chunk(json!({"tool_calls": [{"index": index, "function": {"arguments": arguments}}]}), None));
                }
            }
        } else if let Some(content) = &choice.message.content {
            chunks.push(chunk(json!({"content": content}), None));
        }
        chunks.push(chunk(json!({}), Some(&choice.finish_reason)));
    }
    chunks.push(STREAM_END.to_string());
    chunks
}
