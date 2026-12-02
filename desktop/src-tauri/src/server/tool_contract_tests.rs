// Included inside the server test module to share its isolated router/mock fixtures.
fn tool_body() -> serde_json::Value {
    serde_json::json!({"model":"deepseek:deepseek-chat", "messages":[{"role":"user","content":"read"}], "tools":[{"type":"function","function":{"name":"read_file","strict":true,"parameters":{"type":"object","properties":{"path":{"type":"string"}},"required":["path"],"additionalProperties":false}}}]})
}
async fn post_tool(
    app: axum::Router,
    key: &str,
    sid: &str,
    body: serde_json::Value,
) -> (StatusCode, String) {
    let (status, body, _) = post_tool_with_retries(app, key, sid, body).await;
    (status, body)
}

async fn post_tool_with_retries(
    app: axum::Router,
    key: &str,
    sid: &str,
    body: serde_json::Value,
) -> (StatusCode, String, Option<u32>) {
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {key}"))
                .header("x-session-id", sid)
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let retries = response
        .headers()
        .get("x-web2ai-tool-retries")
        .map(|value| value.to_str().unwrap().parse().unwrap());
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap(), retries)
}
const TOOL_REPLY: &str =
    r#"{"kind":"tool_calls","calls":[{"name":"read_file","arguments":{"path":"data.json"}}]}"#;
const TOOL_FINAL: &str = r#"{"kind":"final","content":"verified"}"#;

#[tokio::test]
async fn tool_retry_header_counts_corrections_on_json_sse_and_errors_and_resets_per_request() {
    for streaming in [false, true] {
        let mock = Arc::new(MockDeepSeekProvider::new(
            vec!["invalid", TOOL_REPLY, TOOL_REPLY, "invalid", "invalid"],
            vec![],
        ));
        let (app, _db, key, tmp) = setup_mock_app(mock);
        for (sid, expected_status, expected_retries) in [
            ("corrected", StatusCode::OK, 1),
            ("clean", StatusCode::OK, 0),
            ("failed", StatusCode::BAD_GATEWAY, 1),
        ] {
            let mut body = tool_body();
            body["stream"] = serde_json::json!(streaming);
            let (status, _, retries) = post_tool_with_retries(app.clone(), &key, sid, body).await;
            assert_eq!(status, expected_status);
            assert_eq!(retries, Some(expected_retries));
        }
        let _ = std::fs::remove_file(tmp);
    }
}

#[tokio::test]
async fn tool_http_session_round_trip_preserves_calls_and_clean_history() {
    let mock = Arc::new(MockDeepSeekProvider::new(
        vec![TOOL_REPLY, TOOL_FINAL],
        vec![],
    ));
    let (app, db, key, tmp) = setup_mock_app(mock.clone());
    let (status, body) = post_tool(app.clone(), &key, "tools_session", tool_body()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let first: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(first["choices"][0]["finish_reason"], "tool_calls");
    assert!(first["choices"][0]["message"]["content"].is_null());
    let id = first["choices"][0]["message"]["tool_calls"][0]["id"].clone();
    let mut second = tool_body();
    second["messages"] =
        serde_json::json!([{"role":"tool","tool_call_id":id,"content":"file body"}]);
    second["stream"] = serde_json::json!(true);
    let (status, stream) = post_tool(app, &key, "tools_session", second).await;
    assert_eq!(status, StatusCode::OK, "{stream}");
    assert!(stream.contains("verified") && stream.contains("data: [DONE]"));
    let saved = db
        .get_session_data("tools_session", Some(&Database::get_api_key_hash(&key)))
        .unwrap()
        .unwrap();
    let history = saved["history"].as_array().unwrap();
    assert_eq!(history.len(), 4);
    assert_eq!(history[1]["tool_calls"][0]["id"], id);
    assert_eq!(history[2]["tool_call_id"], id);
    assert!(!serde_json::to_string(&saved)
        .unwrap()
        .contains("WEB2AI FUNCTION CONTRACT"));
    assert!(!saved.contains_key("deepseek_chat_session_id"));
    assert!(mock.recorded_prompts()[1].contains("file body"));
    let _ = std::fs::remove_file(tmp);
}

#[tokio::test]
async fn tool_http_retries_once_and_does_not_save_invalid_output() {
    let mock = Arc::new(MockDeepSeekProvider::new(
        vec!["invalid", TOOL_REPLY, "invalid", "invalid"],
        vec![],
    ));
    let (app, db, key, tmp) = setup_mock_app(mock.clone());
    let (status, _) = post_tool(app.clone(), &key, "retry_ok", tool_body()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(mock.recorded_prompts().len(), 2);
    let saved = db
        .get_session_data("retry_ok", Some(&Database::get_api_key_hash(&key)))
        .unwrap()
        .unwrap();
    assert!(!serde_json::to_string(&saved)
        .unwrap()
        .contains("VALIDATION FEEDBACK"));
    let mut body = tool_body();
    body["stream"] = serde_json::json!(true);
    let (status, body) = post_tool(app, &key, "retry_failed", body).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    let error: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(error["error"]["code"], "invalid_tool_output");
    assert!(db
        .get_session_data("retry_failed", Some(&Database::get_api_key_hash(&key)))
        .unwrap()
        .is_none());
    assert_eq!(mock.recorded_prompts().len(), 4);
    let _ = std::fs::remove_file(tmp);
}

#[tokio::test]
async fn tool_http_invalid_request_is_openai_error_before_upstream_call() {
    let mock = Arc::new(MockDeepSeekProvider::new(vec![], vec![]));
    let (app, _db, key, tmp) = setup_mock_app(mock.clone());
    let mut bad = tool_body();
    bad["tool_choice"] = serde_json::json!({"type":"function","function":{"name":"missing"}});
    let (status, body) = post_tool(app.clone(), &key, "bad_choice", bad).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body).unwrap()["error"]["param"],
        "tool_choice"
    );
    let mut bad = tool_body();
    bad["messages"] = serde_json::json!([{"role":"tool","tool_call_id":"orphan","content":"x"}]);
    let (status, _) = post_tool(app.clone(), &key, "orphan", bad).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let mut bad = tool_body();
    bad["tools"] = serde_json::json!([{"type":"custom"}]);
    let (status, body) = post_tool(app, &key, "bad_shape", bad).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body).unwrap()["error"]["type"],
        "invalid_request_error"
    );
    assert!(mock.recorded_prompts().is_empty());
    let _ = std::fs::remove_file(tmp);
}

#[tokio::test]
async fn tool_http_parallel_calls_accept_reversed_results_without_session_header() {
    let multiple = r#"{"kind":"tool_calls","calls":[{"name":"read_file","arguments":{"path":"a"}},{"name":"read_file","arguments":{"path":"b"}}]}"#;
    let mock = Arc::new(MockDeepSeekProvider::new(
        vec![multiple, TOOL_FINAL],
        vec![],
    ));
    let (app, _db, key, tmp) = setup_mock_app(mock);
    let (status, body) = post_tool(app.clone(), &key, "parallel_first", tool_body()).await;
    assert_eq!(status, StatusCode::OK);
    let response: serde_json::Value = serde_json::from_str(&body).unwrap();
    let message = response["choices"][0]["message"].clone();
    let calls = message["tool_calls"].as_array().unwrap();
    let mut req = tool_body();
    req["messages"] = serde_json::json!([{"role":"user","content":"read"},message,
        {"role":"tool","tool_call_id":calls[1]["id"],"content":"b"},
        {"role":"tool","tool_call_id":calls[0]["id"],"content":"a"}]);
    // A fresh session proves the portable full-history loop does not depend on the custom header.
    let (status, body) = post_tool(app, &key, "parallel_new_session", req).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body).unwrap()["choices"][0]["message"]
            ["content"],
        "verified"
    );
    let _ = std::fs::remove_file(tmp);
}

#[tokio::test]
async fn tool_http_sessions_remain_isolated_when_requests_are_concurrent() {
    let mock = Arc::new(MockDeepSeekProvider::new(
        vec![TOOL_REPLY, TOOL_REPLY],
        vec![],
    ));
    let (app, db, key, tmp) = setup_mock_app(mock);
    let (a, b) = tokio::join!(
        post_tool(app.clone(), &key, "tool_a", tool_body()),
        post_tool(app, &key, "tool_b", tool_body())
    );
    assert_eq!(a.0, StatusCode::OK);
    assert_eq!(b.0, StatusCode::OK);
    let a = db
        .get_session_data("tool_a", Some(&Database::get_api_key_hash(&key)))
        .unwrap()
        .unwrap();
    let b = db
        .get_session_data("tool_b", Some(&Database::get_api_key_hash(&key)))
        .unwrap()
        .unwrap();
    assert_ne!(
        a["history"][1]["tool_calls"][0]["id"],
        b["history"][1]["tool_calls"][0]["id"]
    );
    let _ = std::fs::remove_file(tmp);
}

struct ToolFailureProvider {
    attempts: std::sync::Mutex<Vec<(String, String)>>,
}
#[async_trait::async_trait]
impl crate::providers::Provider for ToolFailureProvider {
    fn id(&self) -> &'static str {
        "deepseek"
    }
    fn models(&self) -> Vec<crate::openai::ModelObject> {
        vec![crate::openai::ModelObject::new(
            "deepseek-chat",
            "deepseek",
            "test",
        )]
    }
    fn error_policy(&self) -> crate::providers::ProviderErrorPolicy {
        crate::providers::ProviderErrorPolicy::default()
    }
    async fn chat_completions(
        &self,
        creds: &crate::providers::ProviderCredentials,
        req: &ChatCompletionRequest,
        session: &mut serde_json::Map<String, serde_json::Value>,
        _: &[crate::session::ImageAttachment],
    ) -> Result<crate::openai::ChatCompletionResponse, crate::providers::ProviderError> {
        let token = creds.token.clone().unwrap();
        let prompt = req
            .messages
            .last()
            .unwrap()
            .content
            .as_ref()
            .unwrap()
            .as_str()
            .unwrap()
            .to_string();
        self.attempts.lock().unwrap().push((token.clone(), prompt));
        assert!(!session.contains_key("deepseek_chat_session_id"));
        match token.as_str() {
            "tok_test" => Err(crate::providers::ProviderError::RateLimited {
                code: 429,
                retry_after: None,
                scope: crate::providers::RateLimitScope::Profile,
            }),
            "tok_timeout" => Err(crate::providers::ProviderError::Upstream {
                status: 504,
                body: "upstream timeout".into(),
            }),
            "tok_wait" => std::future::pending().await,
            _ => Ok(crate::openai::ChatCompletionResponse::simple(
                &req.model, TOOL_FINAL, None,
            )),
        }
    }
    async fn chat_completions_stream(
        &self,
        _: &crate::providers::ProviderCredentials,
        _: &ChatCompletionRequest,
        _: &serde_json::Map<String, serde_json::Value>,
        _: &[crate::session::ImageAttachment],
    ) -> Result<crate::providers::ProviderStream, crate::providers::ProviderError> {
        unreachable!("tool streaming must use buffered validated result")
    }
}

#[tokio::test]
async fn tool_http_failover_rebuilds_transcript_after_database_restart() {
    let mock = Arc::new(ToolFailureProvider {
        attempts: std::sync::Mutex::new(Vec::new()),
    });
    let (_app, db, key, tmp) = setup_mock_app(mock.clone());
    let first_profile = db.list_profiles_by_type("deepseek").unwrap()[0].id.clone();
    db.create_profile(CreateProfileInput {
        provider_type: "deepseek".into(),
        name: "healthy".into(),
        token: Some("tok_good".into()),
        cookie: None,
        is_active: Some(true),
    })
    .unwrap();
    let mut saved = serde_json::Map::new();
    saved.insert("history".into(), serde_json::json!([
        {"role":"user","content":"prior context"},
        {"role":"assistant","content":null,"tool_calls":[{"id":"previous","type":"function","function":{"name":"read_file","arguments":"{}"}}]}
    ]));
    saved.insert("profile_id".into(), serde_json::json!(first_profile));
    saved.insert(
        "deepseek_chat_session_id".into(),
        serde_json::json!("stale"),
    );
    db.save_session_data(
        "restart_tools",
        &saved,
        Some(&Database::get_api_key_hash(&key)),
    )
    .unwrap();
    // Reopen SQLite and create a new manager to exercise persistence rather than in-memory state.
    let reopened = Arc::new(Database::open(&tmp).unwrap());
    let app = build_router(AppState {
        db: reopened.clone(),
        registry: Arc::new(ProviderRegistry::with_providers(vec![mock.clone()])),
        load_balancer: Arc::new(ProfileLoadBalancer::new()),
        session_manager: Arc::new(VirtualSessionManager::new()),
        app_handle: None,
    });
    let mut request = tool_body();
    request["messages"] = serde_json::json!([{"role":"tool","tool_call_id":"previous","content":"actual file contents"}]);
    request["stream"] = serde_json::json!(true);
    let (status, body) = post_tool(app, &key, "restart_tools", request).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let attempts = mock.attempts.lock().unwrap();
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0].0, "tok_test");
    assert_eq!(attempts[1].0, "tok_good");
    assert!(
        attempts[1].1.contains("prior context") && attempts[1].1.contains("actual file contents")
    );
    assert_eq!(
        reopened
            .get_session_data("restart_tools", Some(&Database::get_api_key_hash(&key)))
            .unwrap()
            .unwrap()["history"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    assert!(db
        .list_profiles_by_type("deepseek")
        .unwrap()
        .iter()
        .all(|p| p.is_active));
    let _ = std::fs::remove_file(tmp);
}

#[tokio::test]
async fn tool_http_timeout_is_json_error_and_cancel_does_not_commit_history() {
    for token in ["tok_timeout", "tok_wait"] {
        let mock = Arc::new(ToolFailureProvider {
            attempts: std::sync::Mutex::new(Vec::new()),
        });
        let (app, db, key, tmp) = setup_mock_app(mock);
        let id = db.list_profiles_by_type("deepseek").unwrap()[0].id.clone();
        db.update_profile(
            &id,
            crate::db::UpdateProfileInput {
                token: Some(token.into()),
                name: None,
                cookie: None,
                is_active: None,
            },
        )
        .unwrap();
        let future = post_tool(app, &key, "tool_timeout", tool_body());
        if token == "tok_timeout" {
            let (status, body) = future.await;
            assert_eq!(status, StatusCode::GATEWAY_TIMEOUT);
            let error: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert_eq!(error["error"]["code"], "upstream_error");
        } else {
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(20), future)
                    .await
                    .is_err()
            );
        }
        assert!(db
            .get_session_data("tool_timeout", Some(&Database::get_api_key_hash(&key)))
            .unwrap()
            .is_none());
        let _ = std::fs::remove_file(tmp);
    }
}

#[tokio::test]
async fn tool_openapi_describes_request_response_and_sse() {
    let mock = Arc::new(MockDeepSeekProvider::new(vec![], vec![]));
    let (app, _db, _key, tmp) = setup_mock_app(mock);
    let response = app
        .oneshot(
            Request::builder()
                .uri("/openapi.json")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let schema: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        schema["components"]["schemas"]["ChatCompletionRequest"]["properties"]
            ["parallel_tool_calls"]["default"],
        true
    );
    assert!(schema["components"]["schemas"]["ChatMessage"]["properties"]["tool_calls"].is_object());
    assert!(
        schema["paths"]["/v1/chat/completions"]["post"]["responses"]["200"]["content"]
            ["text/event-stream"]
            .is_object()
    );
    let _ = std::fs::remove_file(tmp);
}

#[tokio::test]
async fn tool_transcript_with_json_response_format_returns_explicit_400() {
    let mock = Arc::new(MockDeepSeekProvider::new(vec![], vec![]));
    let (app, _db, key, tmp) = setup_mock_app(mock.clone());
    let mut body = tool_body();
    body.as_object_mut().unwrap().remove("tools");
    body["response_format"] = serde_json::json!({"type":"json_object"});
    body["messages"] = serde_json::json!([
        {"role":"user","content":"read"},
        {"role":"assistant","content":null,"tool_calls":[{"id":"a","type":"function","function":{"name":"read_file","arguments":"{}"}}]},
        {"role":"tool","tool_call_id":"a","content":"ok"}
    ]);
    let (status, body) = post_tool(app, &key, "json_tools", body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body).unwrap()["error"]["param"],
        "response_format"
    );
    assert!(mock.recorded_prompts().is_empty());
    let _ = std::fs::remove_file(tmp);
}

#[test]
fn explicit_api_key_requirement_overrides_debug_and_disabled_auth() {
    assert!(auth_disabled_for(true, "", ""));
    assert!(!auth_disabled_for(false, "", ""));
    assert!(!auth_disabled_for(true, "true", "true"));
    assert!(!auth_disabled_for(false, "true", "true"));
    assert!(auth_disabled_for(false, "true", ""));
    assert!(auth_disabled_for(false, "", "false"));
}
