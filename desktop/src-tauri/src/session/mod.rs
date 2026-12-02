use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use regex::Regex;
use serde_json::{json, Map, Value};
use tokio::sync::Mutex as AsyncMutex;

use crate::openai::ChatMessage;

const MAX_HISTORY_TURNS: usize = 50;

pub struct VirtualSessionManager {
    session_locks: Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
}

impl Default for VirtualSessionManager {
    fn default() -> Self {
        Self::new()
    }
}

impl VirtualSessionManager {
    pub fn new() -> Self {
        Self {
            session_locks: Mutex::new(HashMap::new()),
        }
    }

    pub fn get_lock(&self, session_id: &str) -> Arc<AsyncMutex<()>> {
        let mut locks = self.session_locks.lock().unwrap_or_else(|e| e.into_inner());
        if locks.len() >= 2000 {
            let unlocked: Vec<String> = locks
                .iter()
                .filter(|(_, l)| l.try_lock().is_ok())
                .take(500)
                .map(|(k, _)| k.clone())
                .collect();
            for k in unlocked {
                locks.remove(&k);
            }
        }
        locks
            .entry(session_id.to_string())
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone()
    }

    pub fn resolve_session_id(&self, header_val: Option<&str>) -> String {
        if let Some(raw) = header_val {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && trimmed.len() <= 256 {
                return trimmed.to_string();
            }
        }
        let ts = chrono::Utc::now().timestamp_millis();
        format!("{}{}", uuid::Uuid::new_v4().simple(), ts)
    }
}

pub fn extract_text(content: Option<&Value>) -> String {
    let Some(val) = content else {
        return String::new();
    };
    match val {
        Value::String(s) => s.clone(),
        Value::Array(arr) => arr
            .iter()
            .filter_map(|part| {
                if part.get("type").and_then(|v| v.as_str()) == Some("text") {
                    part.get("text")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .map(|s| s.to_string())
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join(" "),
        other => other.to_string(),
    }
}

pub fn parse_cookie(cookie_str: &str, name: &str) -> Option<String> {
    let escaped = regex::escape(name);
    let pattern = format!(r"(?:^|;\s*){escaped}=([^;]+)");
    let re = Regex::new(&pattern).ok()?;
    re.captures(cookie_str)
        .and_then(|caps| caps.get(1))
        .map(|m| m.as_str().to_string())
}

#[derive(Debug, Clone)]
pub struct ImageAttachment {
    pub filename: String,
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

pub async fn extract_images(
    client: &wreq::Client,
    content: Option<&Value>,
) -> Vec<ImageAttachment> {
    let Some(Value::Array(parts)) = content else {
        return Vec::new();
    };

    let mut results = Vec::new();
    for (idx, part) in parts.iter().enumerate() {
        let part_type = part.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let url_opt = if part_type == "image_url" {
            match part.get("image_url") {
                Some(Value::Object(obj)) => obj.get("url").and_then(|v| v.as_str()),
                Some(Value::String(s)) => Some(s.as_str()),
                _ => None,
            }
        } else if part_type == "input_file" || part_type == "file_url" {
            part.get("file_url")
                .or_else(|| part.get("url"))
                .and_then(|v| v.as_str())
        } else {
            None
        };

        let Some(raw_url) = url_opt.map(str::trim).filter(|u| !u.is_empty()) else {
            continue;
        };

        if let Some(rest) = raw_url.strip_prefix("data:") {
            if let Some((meta, b64)) = rest.split_once(";base64,") {
                let mime = if meta.is_empty() {
                    "image/png".to_string()
                } else {
                    meta.to_string()
                };
                let ext = mime
                    .split('/')
                    .nth(1)
                    .unwrap_or("png")
                    .replace("jpeg", "jpg");
                if let Ok(bytes) = BASE64.decode(b64.trim()) {
                    results.push(ImageAttachment {
                        filename: format!("image_{idx}.{ext}"),
                        mime_type: mime,
                        bytes,
                    });
                }
            }
        } else if raw_url.starts_with("http://") || raw_url.starts_with("https://") {
            if let Ok(resp) = client
                .get(raw_url)
                .timeout(std::time::Duration::from_secs(15))
                .send()
                .await
            {
                if resp.status().as_u16() == 200 {
                    let mime = resp
                        .headers()
                        .get("content-type")
                        .and_then(|v| v.to_str().ok())
                        .and_then(|s| s.split(';').next())
                        .map(|s| s.trim().to_lowercase())
                        .unwrap_or_else(|| "image/jpeg".to_string());
                    let ext = mime
                        .split('/')
                        .nth(1)
                        .unwrap_or("jpg")
                        .replace("jpeg", "jpg");
                    if let Ok(bytes) = resp.bytes().await {
                        results.push(ImageAttachment {
                            filename: format!("image_{idx}.{ext}"),
                            mime_type: mime,
                            bytes: bytes.to_vec(),
                        });
                    }
                }
            }
        }
    }

    results
}

/// Full client histories are authoritative. Incremental batches merge only by exact,
/// ordered overlap; equal user text in a new turn is still a distinct message.
pub fn sync_full_history(
    messages: &[ChatMessage],
    session_data: &mut Map<String, Value>,
) -> Vec<Value> {
    let incoming: Vec<Value> = messages
        .iter()
        .map(|m| serde_json::to_value(m).expect("serializable message"))
        .collect();
    let mut history = session_data
        .get("history")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    // Normalize old text-only messages through the current schema for overlap comparisons.
    for item in &mut history {
        if let Ok(message) = serde_json::from_value::<ChatMessage>(item.clone()) {
            *item = serde_json::to_value(message).expect("serializable message");
        }
    }
    let full = incoming.len() > 1
        && incoming
            .first()
            .is_some_and(|m| matches!(m["role"].as_str(), Some("system" | "developer" | "user")));
    if full {
        history = incoming;
    } else {
        let overlap = if incoming.len() == 1 && incoming[0]["role"] == "user" {
            0
        } else {
            (1..=incoming.len().min(history.len()))
                .rev()
                .find(|&n| history[history.len() - n..] == incoming[..n])
                .unwrap_or(0)
        };
        history.extend(incoming.into_iter().skip(overlap));
    }
    session_data.insert("history".into(), Value::Array(history.clone()));
    history
}

fn compact_history(session_data: &mut Map<String, Value>) {
    let Some(history) = session_data
        .get_mut("history")
        .and_then(Value::as_array_mut)
    else {
        return;
    };
    if history.len() <= MAX_HISTORY_TURNS {
        return;
    }
    // Cut only at user boundaries, so an assistant call and all its results stay together.
    let target = history.len() - MAX_HISTORY_TURNS;
    if let Some(start) = (target..history.len()).find(|&i| history[i]["role"] == "user") {
        let mut retained: Vec<Value> = history[..start]
            .iter()
            .filter(|m| m["role"] == "system" || m["role"] == "developer")
            .cloned()
            .collect();
        retained.extend_from_slice(&history[start..]);
        *history = retained;
    }
}

pub fn sync_and_get_history(
    messages: &[ChatMessage],
    session_data: &mut Map<String, Value>,
) -> Vec<(String, String)> {
    let history = sync_full_history(messages, session_data);
    compact_history(session_data);
    history
        .iter()
        .map(|m| {
            (
                m["role"].as_str().unwrap_or("user").to_string(),
                extract_text(m.get("content")),
            )
        })
        .collect()
}

pub fn append_response(
    session_data: &mut Map<String, Value>,
    message: &crate::openai::ResponseMessage,
) {
    let mut arr = session_data
        .get("history")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    // Reasoning is a response extension, not part of the portable tool transcript.
    arr.push(json!({"role": "assistant", "content": message.content}));
    if let Some(calls) = &message.tool_calls {
        arr.last_mut().unwrap()["tool_calls"] =
            serde_json::to_value(calls).expect("serializable calls");
    }
    session_data.insert("history".into(), Value::Array(arr));
    compact_history(session_data);
}

pub fn append_assistant_message(session_data: &mut Map<String, Value>, content: &str) {
    if content.is_empty() {
        return;
    }
    append_response(
        session_data,
        &crate::openai::ResponseMessage {
            role: "assistant".into(),
            content: Some(content.into()),
            reasoning_content: None,
            tool_calls: None,
        },
    );
}

pub fn format_prompt_with_history(
    history: &[(String, String)],
    current_user_prompt: &str,
) -> String {
    let system_msgs: Vec<&str> = history
        .iter()
        .filter(|(r, _)| r == "system" || r == "developer")
        .map(|(_, c)| c.as_str())
        .collect();
    let mut prior: Vec<(&str, &str)> = history
        .iter()
        .filter(|(r, _)| r != "system" && r != "developer")
        .map(|(r, c)| (r.as_str(), c.as_str()))
        .collect();

    if let Some((role, content)) = prior.last() {
        if *role == "user" && content.trim() == current_user_prompt.trim() {
            prior.pop();
        }
    }

    let mut sections = Vec::new();
    if !system_msgs.is_empty() {
        sections.push(format!("[System]\n{}", system_msgs.join("\n")));
    }
    if !prior.is_empty() {
        let lines: Vec<String> = prior
            .iter()
            .map(|(r, c)| {
                let label = if *r == "assistant" {
                    "Assistant"
                } else {
                    "User"
                };
                format!("{label}: {c}")
            })
            .collect();
        sections.push(format!("[Previous conversation]\n{}", lines.join("\n")));
    }
    if sections.is_empty() {
        return current_user_prompt.to_string();
    }
    sections.push(format!("[Current message]\n{current_user_prompt}"));
    sections.join("\n\n")
}

#[cfg(test)]
mod tool_history_tests {
    use super::*;
    fn messages(value: Value) -> Vec<ChatMessage> {
        serde_json::from_value(value).unwrap()
    }
    #[test]
    fn repeated_user_text_is_not_lost_and_full_history_is_authoritative() {
        let mut session = Map::new();
        let same = messages(json!([{"role":"user","content":"same"}]));
        sync_full_history(&same, &mut session);
        append_assistant_message(&mut session, "ok");
        assert_eq!(sync_full_history(&same, &mut session).len(), 3);
        let full = messages(
            json!([{"role":"user","content":"same"},{"role":"assistant","content":"ok"},{"role":"user","content":"same"}]),
        );
        assert_eq!(sync_full_history(&full, &mut session).len(), 3);
        assert_eq!(sync_full_history(&full, &mut session).len(), 3);
    }
    #[test]
    fn long_common_prefixes_and_incremental_tool_batches_survive() {
        let mut session = Map::new();
        let prefix = "a".repeat(100);
        sync_full_history(
            &messages(json!([{"role":"user","content":format!("{prefix}1")} ])),
            &mut session,
        );
        sync_full_history(
            &messages(json!([{"role":"user","content":format!("{prefix}2")} ])),
            &mut session,
        );
        assert_eq!(session["history"].as_array().unwrap().len(), 2);
        let batch = messages(
            json!([{"role":"tool","tool_call_id":"a","content":"same"},{"role":"tool","tool_call_id":"b","content":"same"}]),
        );
        assert_eq!(sync_full_history(&batch, &mut session).len(), 4);
        assert_eq!(sync_full_history(&batch, &mut session).len(), 4);
    }
    #[test]
    fn compaction_keeps_call_result_groups_and_system_messages() {
        let mut session = Map::new();
        let mut history = vec![json!({"role":"system","content":"rules"})];
        for i in 0..30 {
            history.extend([json!({"role":"user","content":format!("{i}")}), json!({"role":"assistant","content":null,"tool_calls":[{"id":format!("call_{i}"),"type":"function","function":{"name":"x","arguments":"{}"}}]}), json!({"role":"tool","tool_call_id":format!("call_{i}"),"content":"ok"})]);
        }
        session.insert("history".into(), json!(history));
        compact_history(&mut session);
        let compacted = session["history"].as_array().unwrap();
        assert_eq!(compacted[0]["role"], "system");
        assert_eq!(compacted[1]["role"], "user");
        crate::tool_calling::validate_history(compacted).unwrap();
        assert!(compacted.len() <= MAX_HISTORY_TURNS + 1);
    }
}
