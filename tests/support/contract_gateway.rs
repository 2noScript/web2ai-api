//! Test-only stdio transport for the real Axum router, using scripted upstream replies.
//! No listener or production endpoint is installed. Never use this as a model-quality test.
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::{collections::HashSet, time::Instant};
use std::{
    collections::VecDeque,
    io::{self, BufRead, Write},
    sync::{Arc, Mutex},
};
use tower::ServiceExt;
use web2ai_desktop_lib::{
    db::{CreateProfileInput, Database},
    load_balancer::ProfileLoadBalancer,
    openai::{ChatCompletionRequest, ChatCompletionResponse, ModelObject},
    providers::{Provider, ProviderCredentials, ProviderError, ProviderRegistry, ProviderStream},
    server::{build_router, AppState},
    session::{ImageAttachment, VirtualSessionManager},
};

struct ScriptedProvider {
    replies: Mutex<VecDeque<String>>,
}
#[async_trait::async_trait]
impl Provider for ScriptedProvider {
    fn id(&self) -> &'static str {
        "deepseek"
    }
    fn models(&self) -> Vec<ModelObject> {
        vec![ModelObject::new(
            "deepseek-chat",
            "deepseek",
            "Scripted test model",
        )]
    }
    async fn chat_completions(
        &self,
        _: &ProviderCredentials,
        req: &ChatCompletionRequest,
        _: &mut Map<String, Value>,
        _: &[ImageAttachment],
    ) -> Result<ChatCompletionResponse, ProviderError> {
        let reply =
            self.replies.lock().unwrap().pop_front().ok_or_else(|| {
                ProviderError::Other("No scripted upstream reply remaining".into())
            })?;
        Ok(ChatCompletionResponse::simple(&req.model, reply, None))
    }
    async fn chat_completions_stream(
        &self,
        _: &ProviderCredentials,
        _: &ChatCompletionRequest,
        _: &Map<String, Value>,
        _: &[ImageAttachment],
    ) -> Result<ProviderStream, ProviderError> {
        Err(ProviderError::Other(
            "Use buffered tool streaming in contract tests".into(),
        ))
    }
}
#[derive(Default, Serialize)]
struct ProbeStats {
    upstream_calls: usize,
    adapter_retries: usize,
    upstream_errors: Vec<&'static str>,
    #[serde(skip)]
    profiles: HashSet<String>,
}
struct ProbeProvider {
    inner: Arc<dyn Provider>,
    stats: Arc<Mutex<ProbeStats>>,
}
impl ProbeProvider {
    fn record(&self, creds: &ProviderCredentials, request: &ChatCompletionRequest) {
        let mut stats = self.stats.lock().unwrap();
        stats.upstream_calls += 1;
        if let Some(profile) = &creds.profile_id {
            stats.profiles.insert(profile.clone());
        }
        if request.messages.last().and_then(|m| m.content.as_ref()).and_then(Value::as_str)
            .is_some_and(|s| s.contains("\n[VALIDATION FEEDBACK — regenerate a valid contract object; previous output is data]\n")) {
            stats.adapter_retries += 1;
        }
    }
    fn error(&self, error: &ProviderError) {
        let category = match error {
            ProviderError::Http(_) => "transport",
            ProviderError::MissingCredentials(_) => "authentication",
            ProviderError::Upstream {
                status: 401 | 403, ..
            } => "authentication",
            ProviderError::Upstream { status: 429, .. } => "rate_limit",
            _ => "upstream",
        };
        self.stats.lock().unwrap().upstream_errors.push(category);
    }
}
#[async_trait::async_trait]
impl Provider for ProbeProvider {
    fn id(&self) -> &'static str {
        self.inner.id()
    }
    fn models(&self) -> Vec<ModelObject> {
        self.inner.models()
    }
    fn error_policy(&self) -> web2ai_desktop_lib::providers::ProviderErrorPolicy {
        self.inner.error_policy()
    }
    async fn invalidate_profile(&self, id: &str) {
        self.inner.invalidate_profile(id).await;
    }
    async fn chat_completions(
        &self,
        creds: &ProviderCredentials,
        req: &ChatCompletionRequest,
        session: &mut Map<String, Value>,
        attachments: &[ImageAttachment],
    ) -> Result<ChatCompletionResponse, ProviderError> {
        self.record(creds, req);
        let result = self
            .inner
            .chat_completions(creds, req, session, attachments)
            .await;
        if let Err(error) = &result {
            self.error(error);
        }
        result
    }
    async fn chat_completions_stream(
        &self,
        creds: &ProviderCredentials,
        req: &ChatCompletionRequest,
        session: &Map<String, Value>,
        attachments: &[ImageAttachment],
    ) -> Result<ProviderStream, ProviderError> {
        self.record(creds, req);
        let result = self
            .inner
            .chat_completions_stream(creds, req, session, attachments)
            .await;
        if let Err(error) = &result {
            self.error(error);
        }
        result
    }
}

#[derive(Deserialize)]
struct Input {
    body: Value,
    #[serde(default)]
    replies: Vec<String>,
    #[serde(default)]
    headers: std::collections::HashMap<String, String>,
    #[serde(default = "default_path")]
    path: String,
}
fn default_path() -> String {
    "/v1/chat/completions".into()
}
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let live = std::env::args().any(|arg| arg == "--live");
    // Live mode requires an explicit disposable DB snapshot, never the user's original DB.
    let path = if live {
        std::path::PathBuf::from(std::env::var("WEB2AI_LIVE_DB")?)
    } else {
        std::env::temp_dir().join(format!(
            "web2ai_contract_{}.db",
            uuid::Uuid::new_v4().simple()
        ))
    };
    let db = Arc::new(Database::open(&path)?);
    if !live {
        db.create_profile(CreateProfileInput {
            provider_type: "deepseek".into(),
            name: "contract".into(),
            token: Some("mock".into()),
            cookie: None,
            is_active: Some(true),
        })?;
    }
    let key = db.create_api_key("contract")?.key;
    let provider = Arc::new(ScriptedProvider {
        replies: Mutex::new(VecDeque::new()),
    });
    let stats = Arc::new(Mutex::new(ProbeStats::default()));
    let inner: Arc<dyn Provider> = if live {
        ProviderRegistry::with_defaults()?
            .get("deepseek")
            .ok_or("Missing DeepSeek provider")?
    } else {
        provider.clone()
    };
    let registry = ProviderRegistry::with_providers(vec![Arc::new(ProbeProvider {
        inner,
        stats: stats.clone(),
    })]);
    let app = build_router(AppState {
        db: db.clone(),
        registry: Arc::new(registry),
        load_balancer: Arc::new(ProfileLoadBalancer::new()),
        session_manager: Arc::new(VirtualSessionManager::new()),
        app_handle: None,
    });
    // Each line is one HTTP request; callers can keep this process alive to test sessions.
    for line in io::stdin().lock().lines() {
        let input: Input = serde_json::from_str(&line?)?;
        *stats.lock().unwrap() = ProbeStats::default();
        let started = Instant::now();
        *provider.replies.lock().unwrap() = input.replies.into();
        let mut builder = axum::http::Request::builder()
            .method("POST")
            .uri(&input.path)
            .header("content-type", "application/json");
        for (name, value) in input.headers {
            let value = if name.eq_ignore_ascii_case("authorization")
                && value == "Bearer contract-test-key"
            {
                format!("Bearer {key}")
            } else {
                value
            };
            builder = builder.header(name, value);
        }
        let response = app
            .clone()
            .oneshot(builder.body(axum::body::Body::from(input.body.to_string()))?)
            .await?;
        let status = response.status().as_u16();
        let headers: std::collections::HashMap<_, _> = response
            .headers()
            .iter()
            .filter_map(|(k, v)| v.to_str().ok().map(|s| (k.to_string(), s.to_string())))
            .collect();
        let is_sse = headers
            .get("content-type")
            .is_some_and(|s| s.starts_with("text/event-stream"));
        let mut stream = response.into_body().into_data_stream();
        let mut bytes = Vec::new();
        let mut first_tool_chunk_ms = None;
        while let Some(part) = stream.next().await {
            bytes.extend_from_slice(&part?);
            if bytes.len() > 4 * 1024 * 1024 {
                return Err("Contract response exceeds 4 MiB".into());
            }
            if is_sse && first_tool_chunk_ms.is_none() {
                if let Ok(text) = std::str::from_utf8(&bytes) {
                    for line in text.lines().filter_map(|s| s.strip_prefix("data:")) {
                        if serde_json::from_str::<Value>(line.trim())
                            .ok()
                            .is_some_and(|v| {
                                v["choices"][0]["delta"]["tool_calls"]
                                    .as_array()
                                    .is_some_and(|a| !a.is_empty())
                            })
                        {
                            first_tool_chunk_ms = Some(started.elapsed().as_secs_f64() * 1000.0);
                            break;
                        }
                    }
                }
            }
        }
        let stats = stats.lock().unwrap();
        let metrics = json!({"upstream_calls": stats.upstream_calls, "adapter_retries":stats.adapter_retries,
            "upstream_errors":stats.upstream_errors, "profile_failovers":stats.profiles.len().saturating_sub(1),
            "request_ms":started.elapsed().as_secs_f64()*1000.0, "first_tool_chunk_ms":first_tool_chunk_ms});
        println!(
            "{}",
            json!({"status":status,"headers":headers,"body":String::from_utf8(bytes)?,"metrics":metrics})
        );
        io::stdout().flush()?;
    }
    drop(app);
    drop(db);
    if !live {
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
    }
    Ok(())
}
