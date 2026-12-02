// Router regressions: switching credentials must also switch upstream session ownership.
struct SessionSwitchProvider {
    code: u16,
    stage: &'static str,
    fail_all: bool,
    attempts: std::sync::Mutex<Vec<(String, String, serde_json::Map<String, serde_json::Value>)>>,
}

impl SessionSwitchProvider {
    fn error(&self) -> crate::providers::ProviderError {
        if self.code == 0 {
            crate::providers::ProviderError::Other("token expired".into())
        } else if self.code == 1 {
            crate::providers::ProviderError::SessionExpired
        } else if matches!(self.code, 429 | 40003) && self.stage != "provider_rate_limit" {
            crate::providers::ProviderError::RateLimited {
                code: self.code,
                retry_after: Some(std::time::Duration::from_secs(23)),
                scope: crate::providers::RateLimitScope::Profile,
            }
        } else {
            crate::providers::ProviderError::Upstream {
                status: self.code,
                body: "account rejected".into(),
            }
        }
    }

    fn record(
        &self,
        creds: &crate::providers::ProviderCredentials,
        request: &ChatCompletionRequest,
        session: &serde_json::Map<String, serde_json::Value>,
    ) -> bool {
        let token = creds.token.clone().unwrap();
        let prompt = request
            .messages
            .last()
            .unwrap()
            .content
            .as_ref()
            .unwrap()
            .as_str()
            .unwrap()
            .to_owned();
        self.attempts
            .lock()
            .unwrap()
            .push((token.clone(), prompt, session.clone()));
        if self.code == 1 {
            session
                .get("deepseek_chat_session_id")
                .and_then(|value| value.as_str())
                == Some("old-account-session")
        } else {
            self.fail_all || token == "tok_test"
        }
    }
}

#[async_trait::async_trait]
impl crate::providers::Provider for SessionSwitchProvider {
    fn id(&self) -> &'static str {
        "deepseek"
    }
    fn models(&self) -> Vec<crate::openai::ModelObject> {
        vec![]
    }
    fn error_policy(&self) -> crate::providers::ProviderErrorPolicy {
        crate::providers::ProviderErrorPolicy {
            cooldown_keywords: &["invalid_token", "\"code\":40003"],
            auth_failure_keywords: &["expired token", "token expired"],
            non_retryable_keywords: &[],
        }
    }
    async fn chat_completions(
        &self,
        creds: &crate::providers::ProviderCredentials,
        request: &ChatCompletionRequest,
        session: &mut serde_json::Map<String, serde_json::Value>,
        _: &[crate::session::ImageAttachment],
    ) -> Result<crate::openai::ChatCompletionResponse, crate::providers::ProviderError> {
        if self.record(creds, request, session) {
            if self.stage == "correction"
                && request
                    .messages
                    .last()
                    .and_then(|message| message.content.as_ref())
                    .and_then(|content| content.as_str())
                    .is_some_and(|prompt| {
                        !prompt.contains("[JSON OUTPUT CORRECTION]")
                            && !prompt.contains("[VALIDATION FEEDBACK")
                    })
            {
                return Ok(crate::openai::ChatCompletionResponse::simple(
                    &request.model,
                    "unstructured answer",
                    None,
                ));
            }
            session.insert(
                "deepseek_chat_session_id".into(),
                serde_json::json!("failed-account-session"),
            );
            return Err(self.error());
        }
        session.insert(
            "deepseek_chat_session_id".into(),
            serde_json::json!("new-account-session"),
        );
        let text = if request.tools.is_some() {
            TOOL_REPLY
        } else if request.response_format.is_some() {
            r#"{"ok":true}"#
        } else {
            "recovered"
        };
        Ok(crate::openai::ChatCompletionResponse::simple(
            &request.model,
            text,
            None,
        ))
    }
    async fn chat_completions_stream(
        &self,
        creds: &crate::providers::ProviderCredentials,
        request: &ChatCompletionRequest,
        session: &serde_json::Map<String, serde_json::Value>,
        _: &[crate::session::ImageAttachment],
    ) -> Result<crate::providers::ProviderStream, crate::providers::ProviderError> {
        use crate::providers::StreamEvent;
        let fails = self.record(creds, request, session);
        if fails && self.stage == "open" {
            return Err(self.error());
        }
        let mut meta = serde_json::Map::new();
        meta.insert(
            "deepseek_chat_session_id".into(),
            serde_json::json!(if fails {
                "failed-account-session"
            } else {
                "new-account-session"
            }),
        );
        let mut events = vec![Ok(StreamEvent::SessionMeta(meta))];
        if fails {
            if matches!(self.stage, "correction" | "correction_after_reasoning") {
                if self.stage == "correction_after_reasoning" {
                    events.push(Ok(StreamEvent::Reasoning("thinking".into())));
                }
                events.push(Ok(StreamEvent::Content("unstructured answer".into())));
                return Ok(Box::pin(futures::stream::iter(events)));
            }
            events.push(Ok(StreamEvent::Content(String::new())));
            if self.stage == "late" {
                events.push(Ok(StreamEvent::Content("partial".into())));
            }
            if self.stage == "reasoning" {
                events.push(Ok(StreamEvent::Reasoning("thinking".into())));
            }
            if self.stage == "buffered_json" {
                events.push(Ok(StreamEvent::Content("{\"partial\":".into())));
            }
            events.push(Err(self.error()));
        } else {
            events.push(Ok(StreamEvent::Content(
                if request.response_format.is_some() {
                    "{\"ok\":true}"
                } else {
                    "recovered"
                }
                .into(),
            )));
        }
        Ok(Box::pin(futures::stream::iter(events)))
    }
}

fn seed_switch_session(db: &Database, first: &str, key: &str) {
    let saved = serde_json::json!({
        "credential_version": db.get_profile(first).unwrap().unwrap().credential_version,
        "profile_id": first, "deepseek_chat_session_id":"old-account-session", "deepseek_parent_message_id":7,
        "history":[{"role":"user","content":"remember secret 42"},{"role":"assistant","content":"ack"}]
    });
    db.save_session_data(
        "switch",
        saved.as_object().unwrap(),
        Some(&Database::get_api_key_hash(key)),
    )
    .unwrap();
}

fn add_switch_profile(db: &Database) -> crate::db::Profile {
    db.create_profile(CreateProfileInput {
        provider_type: "deepseek".into(),
        name: "healthy".into(),
        token: Some("tok_good".into()),
        cookie: None,
        is_active: Some(true),
    })
    .unwrap()
}

#[tokio::test]
async fn same_session_waits_for_stream_body_before_starting_next_request() {
    let mock = Arc::new(SessionSwitchProvider {
        code: 429,
        stage: "early",
        fail_all: false,
        attempts: std::sync::Mutex::new(vec![]),
    });
    let (app, db, key, tmp) = setup_mock_app(mock.clone());
    let first = db.list_profiles_by_type("deepseek").unwrap()[0].id.clone();
    db.update_profile(
        &first,
        crate::db::UpdateProfileInput {
            token: Some("tok_good".into()),
            name: None,
            cookie: None,
            is_active: None,
        },
    )
    .unwrap();
    seed_switch_session(&db, &first, &key);
    let request = |prompt: &str| {
        Request::builder()
            .method("POST")
            .uri("/v1/chat/completions")
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {key}"))
            .header("x-session-id", "switch")
            .body(Body::from(
                serde_json::json!({"model":"deepseek:deepseek-chat", "stream":true,
            "messages":[{"role":"user","content":prompt}]})
                .to_string(),
            ))
            .unwrap()
    };
    let first_response = app.clone().oneshot(request("turn one")).await.unwrap();
    assert_eq!(first_response.status(), StatusCode::OK);
    let next_request = request("turn two");
    let mut second = tokio::spawn(async move { app.oneshot(next_request).await.unwrap() });
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(30), &mut second)
            .await
            .is_err()
    );
    assert_eq!(mock.attempts.lock().unwrap().len(), 1);
    axum::body::to_bytes(first_response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let second_response = tokio::time::timeout(std::time::Duration::from_secs(2), second)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(second_response.status(), StatusCode::OK);
    axum::body::to_bytes(second_response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    assert_eq!(mock.attempts.lock().unwrap().len(), 2);
    assert_eq!(
        db.get_session_data("switch", Some(&Database::get_api_key_hash(&key)))
            .unwrap()
            .unwrap()["history"]
            .as_array()
            .unwrap()
            .len(),
        6
    );
    let _ = std::fs::remove_file(tmp);
}

#[tokio::test]
async fn scoped_failover_resets_provider_sessions_and_preserves_history() {
    for code in [401, 429, 40003, 0] {
        for mode in [
            "chat",
            "stream_open",
            "stream_event",
            "tool_json",
            "tool_sse",
        ] {
            let mock = Arc::new(SessionSwitchProvider {
                code,
                stage: if mode == "stream_open" {
                    "open"
                } else {
                    "early"
                },
                fail_all: false,
                attempts: std::sync::Mutex::new(vec![]),
            });
            let (app, db, key, tmp) = setup_mock_app(mock.clone());
            let first = db.list_profiles_by_type("deepseek").unwrap()[0].id.clone();
            let second = add_switch_profile(&db);
            seed_switch_session(&db, &first, &key);
            let mut body = tool_body();
            body["messages"] = serde_json::json!([{"role":"user","content":"continue"}]);
            if !mode.starts_with("tool") {
                body.as_object_mut().unwrap().remove("tools");
            }
            body["stream"] = serde_json::json!(mode.starts_with("stream") || mode == "tool_sse");
            let (status, text) = post_tool(app, &key, "switch", body).await;
            assert_eq!(status, StatusCode::OK, "{code} {mode}: {text}");
            let attempts = mock.attempts.lock().unwrap();
            assert_eq!(attempts.len(), 2, "{code} {mode}");
            assert_eq!(attempts[0].0, "tok_test");
            assert_eq!(attempts[1].0, "tok_good");
            assert!(!attempts[1].2.contains_key("deepseek_chat_session_id"));
            assert!(!attempts[1].2.contains_key("deepseek_parent_message_id"));
            assert!(attempts[1].1.contains("remember secret 42"));
            let saved = db
                .get_session_data("switch", Some(&Database::get_api_key_hash(&key)))
                .unwrap()
                .unwrap();
            assert_eq!(saved["profile_id"], second.id);
            assert_eq!(saved["history"].as_array().unwrap().len(), 4);
            assert_eq!(
                db.list_profiles_by_type("deepseek")
                    .unwrap()
                    .iter()
                    .find(|p| p.id == first)
                    .unwrap()
                    .is_active,
                code != 401 && code != 0
            );
            let _ = std::fs::remove_file(tmp);
        }
    }
}

#[tokio::test]
async fn cooldown_switch_at_request_start_resets_upstream_but_sticky_session_does_not() {
    for streaming in [false, true] {
        for cooldown in [false, true] {
            let mock = Arc::new(SessionSwitchProvider {
                code: 429,
                stage: "early",
                fail_all: false,
                attempts: std::sync::Mutex::new(vec![]),
            });
            let (_, db, key, tmp) = setup_mock_app(mock.clone());
            let first = db.list_profiles_by_type("deepseek").unwrap()[0].id.clone();
            // Make the sticky profile healthy too; the mock rejects only tok_test.
            db.update_profile(
                &first,
                crate::db::UpdateProfileInput {
                    token: Some("tok_sticky".into()),
                    name: None,
                    cookie: None,
                    is_active: None,
                },
            )
            .unwrap();
            add_switch_profile(&db);
            seed_switch_session(&db, &first, &key);
            let lb = Arc::new(ProfileLoadBalancer::new());
            if cooldown {
                lb.cool_down_profile(&first);
            }
            let app = build_router(AppState {
                db: db.clone(),
                registry: Arc::new(ProviderRegistry::with_providers(vec![mock.clone()])),
                load_balancer: lb,
                session_manager: Arc::new(VirtualSessionManager::new()),
                app_handle: None,
            });
            let body = serde_json::json!({"model":"deepseek:deepseek-chat","stream":streaming,"messages":[{"role":"user","content":"continue"}]});
            let (status, text) = post_tool(app, &key, "switch", body).await;
            assert_eq!(status, StatusCode::OK, "{text}");
            let attempts = mock.attempts.lock().unwrap();
            assert_eq!(attempts.len(), 1);
            assert_eq!(
                attempts[0].0,
                if cooldown { "tok_good" } else { "tok_sticky" }
            );
            assert_eq!(
                attempts[0].2.contains_key("deepseek_chat_session_id"),
                !cooldown
            );
            assert_eq!(attempts[0].1.contains("remember secret 42"), cooldown);
            let _ = std::fs::remove_file(tmp);
        }
    }
}

#[tokio::test]
async fn all_rejected_accounts_are_attempted_once_before_http_error() {
    for code in [401, 403, 429, 40003, 0] {
        for streaming in [false, true] {
            let mock = Arc::new(SessionSwitchProvider {
                code,
                stage: "early",
                fail_all: true,
                attempts: std::sync::Mutex::new(vec![]),
            });
            let (app, db, key, tmp) = setup_mock_app(mock.clone());
            let first = db.list_profiles_by_type("deepseek").unwrap()[0].id.clone();
            add_switch_profile(&db);
            seed_switch_session(&db, &first, &key);
            let body = serde_json::json!({"model":"deepseek:deepseek-chat","stream":streaming,"messages":[{"role":"user","content":"continue"}]});
            let (status, _) = post_tool(app, &key, "switch", body).await;
            let expected = match code {
                429 | 40003 => StatusCode::TOO_MANY_REQUESTS,
                403 => StatusCode::FORBIDDEN,
                _ => StatusCode::SERVICE_UNAVAILABLE,
            };
            assert_eq!(status, expected);
            let attempts = mock.attempts.lock().unwrap();
            assert_eq!(attempts.len(), if code == 403 { 1 } else { 2 });
            if code != 403 {
                assert_ne!(attempts[0].0, attempts[1].0);
            } else {
                assert!(db.get_profile(&first).unwrap().unwrap().is_active);
            }
            let _ = std::fs::remove_file(tmp);
        }
    }
}

#[tokio::test]
async fn streaming_never_replays_after_content_or_reasoning_and_next_request_can_switch() {
    for stage in ["late", "reasoning", "buffered_json"] {
        let mock = Arc::new(SessionSwitchProvider {
            code: 429,
            stage,
            fail_all: false,
            attempts: std::sync::Mutex::new(vec![]),
        });
        let (app, db, key, tmp) = setup_mock_app(mock.clone());
        let first = db.list_profiles_by_type("deepseek").unwrap()[0].id.clone();
        add_switch_profile(&db);
        seed_switch_session(&db, &first, &key);
        let mut body = serde_json::json!({"model":"deepseek:deepseek-chat","stream":true,"messages":[{"role":"user","content":"continue"}]});
        if stage == "buffered_json" {
            body["response_format"] = serde_json::json!({"type":"json_object"});
        }
        let (status, text) = post_tool(app.clone(), &key, "switch", body).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        if stage == "buffered_json" {
            assert_eq!(mock.attempts.lock().unwrap().len(), 2);
            assert!(text.contains("ok") && !text.contains("partial"));
        } else {
            assert_eq!(mock.attempts.lock().unwrap().len(), 1);
            assert!(text.contains("rate_limit_exceeded") && !text.contains("recovered"));
            let saved = db
                .get_session_data("switch", Some(&Database::get_api_key_hash(&key)))
                .unwrap()
                .unwrap();
            assert!(
                !saved.contains_key("profile_id")
                    && !saved.contains_key("deepseek_chat_session_id")
            );
            assert_eq!(saved["history"].as_array().unwrap().len(), 2);
            let next = serde_json::json!({"model":"deepseek:deepseek-chat","messages":[{"role":"user","content":"next turn"}]});
            let (status, text) = post_tool(app, &key, "switch", next).await;
            assert_eq!(status, StatusCode::OK, "{text}");
            let attempts = mock.attempts.lock().unwrap();
            assert_eq!(attempts.len(), 2);
            assert_eq!(attempts[1].0, "tok_good");
            assert!(attempts[1].1.contains("remember secret 42"));
        }
        let _ = std::fs::remove_file(tmp);
    }
}

#[tokio::test]
async fn cooldown_returns_retry_after_without_recalling_upstream() {
    use tower::ServiceExt;

    for (code, stage) in [(40003, "sse"), (429, "provider_rate_limit")] {
        for streaming in [false, true] {
            let mock = Arc::new(SessionSwitchProvider {
                code,
                stage,
                fail_all: false,
                attempts: std::sync::Mutex::new(vec![]),
            });
            let (app, db, key, tmp) = setup_mock_app(mock.clone());
            let first = db.list_profiles_by_type("deepseek").unwrap()[0].id.clone();
            seed_switch_session(&db, &first, &key);
            if code == 429 {
                add_switch_profile(&db);
            }
            for _ in 0..2 {
                let request = Request::builder()
                    .method("POST")
                    .uri("/v1/chat/completions")
                    .header("content-type", "application/json")
                    .header("authorization", format!("Bearer {key}"))
                    .header("x-session-id", "switch")
                    .body(axum::body::Body::from(
                        serde_json::json!({
                            "model": "deepseek:deepseek-chat", "stream": streaming,
                            "messages": [{"role": "user", "content": "continue"}]
                        })
                        .to_string(),
                    ))
                    .unwrap();
                let response = app.clone().oneshot(request).await.unwrap();
                assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
                let wait: u64 = response.headers()[header::RETRY_AFTER]
                    .to_str()
                    .unwrap()
                    .parse()
                    .unwrap();
                if code == 40003 {
                    assert_eq!(wait, 23);
                } else {
                    assert!((10..=12).contains(&wait));
                }
            }
            assert_eq!(mock.attempts.lock().unwrap().len(), 1);
            assert!(db.get_profile(&first).unwrap().unwrap().is_active);
            let _ = std::fs::remove_file(tmp);
        }
    }
}

#[tokio::test]
async fn stale_session_rebuilds_with_the_same_profile_in_json_and_sse() {
    for streaming in [false, true] {
        let mock = Arc::new(SessionSwitchProvider {
            code: 1,
            stage: "sse",
            fail_all: false,
            attempts: std::sync::Mutex::new(vec![]),
        });
        let (app, db, key, tmp) = setup_mock_app(mock.clone());
        let first = db.list_profiles_by_type("deepseek").unwrap()[0].id.clone();
        add_switch_profile(&db);
        seed_switch_session(&db, &first, &key);
        let (status, body) = post_tool(
            app,
            &key,
            "switch",
            serde_json::json!({
                "model": "deepseek:deepseek-chat", "stream": streaming,
                "messages": [{"role":"user","content":"continue"}]
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let attempts = mock.attempts.lock().unwrap();
        assert_eq!(attempts.len(), 2);
        assert_eq!(attempts[0].0, attempts[1].0);
        assert_eq!(
            attempts[0].2["deepseek_chat_session_id"],
            "old-account-session"
        );
        assert!(!attempts[1].2.contains_key("deepseek_chat_session_id"));
        assert!(!attempts[1].2.contains_key("deepseek_parent_message_id"));
        assert!(attempts[1].1.contains("remember secret 42"));
        let _ = std::fs::remove_file(tmp);
    }
}

#[tokio::test]
async fn changing_credentials_reactivates_and_invalidates_the_old_upstream_session() {
    let mock = Arc::new(SessionSwitchProvider {
        code: 401,
        stage: "early",
        fail_all: false,
        attempts: std::sync::Mutex::new(vec![]),
    });
    let (app, db, key, tmp) = setup_mock_app(mock.clone());
    let first = db.list_profiles_by_type("deepseek").unwrap()[0].id.clone();
    seed_switch_session(&db, &first, &key);
    let request = serde_json::json!({
        "model": "deepseek:deepseek-chat",
        "messages": [{"role":"user","content":"continue"}]
    });
    let (status, body) = post_tool(app.clone(), &key, "switch", request.clone()).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(body.contains("profile_needs_reauth"));
    let (status, body) = post_tool(app.clone(), &key, "switch", request.clone()).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(body.contains("profile_needs_reauth"));
    assert_eq!(mock.attempts.lock().unwrap().len(), 1);
    let stale = db.get_profile(&first).unwrap().unwrap();
    assert!(stale.needs_reauth && !stale.is_active);
    let updated = db
        .update_profile(
            &first,
            crate::db::UpdateProfileInput {
                name: None,
                token: Some("tok_good".into()),
                cookie: None,
                is_active: None,
            },
        )
        .unwrap();
    assert!(updated.is_active && !updated.needs_reauth);
    assert_ne!(stale.credential_version, updated.credential_version);
    db.mark_profile_needs_reauth(&first, &stale.credential_version)
        .unwrap();
    assert!(!db.get_profile(&first).unwrap().unwrap().needs_reauth);
    let (status, body) = post_tool(app, &key, "switch", request).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let attempts = mock.attempts.lock().unwrap();
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[1].0, "tok_good");
    assert!(!attempts[1].2.contains_key("deepseek_chat_session_id"));
    assert!(attempts[1].1.contains("remember secret 42"));
    let _ = std::fs::remove_file(tmp);
}

#[tokio::test]
async fn two_api_keys_with_the_same_session_header_have_independent_history() {
    let mock = Arc::new(SessionSwitchProvider {
        code: 1,
        stage: "early",
        fail_all: false,
        attempts: std::sync::Mutex::new(vec![]),
    });
    let (app, db, key_a, tmp) = setup_mock_app(mock.clone());
    let key_b = db.create_api_key("other-client").unwrap().key;
    for (key, message) in [
        (&key_a, "first user message"),
        (&key_b, "second user message"),
    ] {
        let (status, body) = post_tool(
            app.clone(),
            key,
            "same-id",
            serde_json::json!({
                "model": "deepseek:deepseek-chat",
                "messages": [{"role":"user","content":message}]
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    let attempts = mock.attempts.lock().unwrap();
    assert!(!attempts[1].2.contains_key("deepseek_chat_session_id"));
    for (key, message) in [
        (&key_a, "first user message"),
        (&key_b, "second user message"),
    ] {
        let saved = db
            .get_session_data("same-id", Some(&Database::get_api_key_hash(key)))
            .unwrap()
            .unwrap();
        assert_eq!(saved["history"].as_array().unwrap().len(), 2);
        assert_eq!(saved["history"][0]["content"], message);
    }
    let _ = std::fs::remove_file(tmp);
}

#[tokio::test]
async fn structured_output_corrections_obey_profile_failover_and_stream_replay_boundaries() {
    for (stream, with_tools, stage) in [
        (false, false, "correction"),
        (true, false, "correction"),
        (false, true, "correction"),
        (true, true, "correction"),
        (true, false, "correction_after_reasoning"),
    ] {
        let mock = Arc::new(SessionSwitchProvider {
            code: 40003,
            stage,
            fail_all: false,
            attempts: std::sync::Mutex::new(vec![]),
        });
        let (app, db, key, tmp) = setup_mock_app(mock.clone());
        let first = db.list_profiles_by_type("deepseek").unwrap()[0].id.clone();
        add_switch_profile(&db);
        seed_switch_session(&db, &first, &key);
        let mut request = if with_tools {
            tool_body()
        } else {
            serde_json::json!({
                "model": "deepseek:deepseek-chat", "response_format": {"type":"json_object"},
                "messages": [{"role":"user","content":"continue"}]
            })
        };
        request["stream"] = serde_json::json!(stream);
        let (status, body) = post_tool(app, &key, "switch", request).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let attempts = mock.attempts.lock().unwrap();
        assert_eq!(attempts[0].0, "tok_test");
        assert_eq!(attempts[1].0, "tok_test");
        if stage == "correction_after_reasoning" {
            assert_eq!(attempts.len(), 2);
            assert!(body.contains("rate_limit_exceeded") && !body.contains("unstructured answer"));
            let saved = db
                .get_session_data("switch", Some(&Database::get_api_key_hash(&key)))
                .unwrap()
                .unwrap();
            assert_eq!(saved["history"].as_array().unwrap().len(), 2);
        } else {
            assert_eq!(attempts.len(), 3);
            assert_eq!(attempts[2].0, "tok_good");
            assert!(!attempts[2].2.contains_key("deepseek_chat_session_id"));
            assert!(attempts[2].1.contains("remember secret 42"));
        }
        let _ = std::fs::remove_file(tmp);
    }
}

#[tokio::test]
async fn request_attempt_budget_caps_the_number_of_profiles_tried() {
    for streaming in [false, true] {
        let mock = Arc::new(SessionSwitchProvider {
            code: 40003,
            stage: "early",
            fail_all: true,
            attempts: std::sync::Mutex::new(vec![]),
        });
        let (app, db, key, tmp) = setup_mock_app(mock.clone());
        for _ in 0..5 {
            add_switch_profile(&db);
        }
        let (status, _) = post_tool(
            app,
            &key,
            "budget",
            serde_json::json!({
                "model": "deepseek:deepseek-chat", "stream": streaming,
                "messages": [{"role":"user","content":"continue"}]
            }),
        )
        .await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(mock.attempts.lock().unwrap().len(), 4);
        let _ = std::fs::remove_file(tmp);
    }
}
