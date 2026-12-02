use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::{Map, Value};

use crate::db::{Database, Profile};
use crate::providers::ProviderErrorPolicy;

const RATE_LIMIT_COOLDOWN: Duration = Duration::from_secs(10);

fn auth_401_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\b401\b").expect("valid 401 regex"))
}

fn retryable_status_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\b(401|429)\b").expect("valid status regex"))
}

#[derive(Debug, thiserror::Error)]
pub enum LoadBalancerError {
    #[error("No active profile found for provider '{0}'.")]
    NoActiveProfile(String),
    #[error("Upstream credentials need to be updated.")]
    NeedsReauth,
    #[error("Available profiles are rate limited.")]
    RateLimited(Duration),
    #[error("Available profiles are cooling down.")]
    CoolingDown,
    #[error("Database error: {0}")]
    Db(#[from] crate::db::DbError),
}

pub struct ProfileLoadBalancer {
    indices: Mutex<HashMap<String, usize>>,
    cooldowns: Mutex<HashMap<CooldownKey, Cooldown>>,
}

#[derive(Hash, Eq, PartialEq)]
enum CooldownKey {
    Profile(String),
    Provider(String),
}

struct Cooldown {
    started_at: Instant,
    delay: Duration,
    rate_limit_failures: u32,
}

impl Cooldown {
    fn remaining(&self, now: Instant) -> Duration {
        self.delay
            .saturating_sub(now.saturating_duration_since(self.started_at))
    }

    fn is_active(&self, now: Instant) -> bool {
        !self.remaining(now).is_zero()
    }
}

impl Default for ProfileLoadBalancer {
    fn default() -> Self {
        Self::new()
    }
}

impl ProfileLoadBalancer {
    pub fn new() -> Self {
        let mut map = HashMap::new();
        map.insert("deepseek".to_string(), 0);
        map.insert("gemini".to_string(), 0);
        map.insert("metaai".to_string(), 0);
        Self {
            indices: Mutex::new(map),
            cooldowns: Mutex::new(HashMap::new()),
        }
    }

    pub fn get_active_profiles(
        &self,
        db: &Database,
        provider_type: &str,
    ) -> Result<Vec<Profile>, LoadBalancerError> {
        let all = db.list_profiles_by_type(provider_type)?;
        let needs_reauth = all.iter().any(|profile| profile.needs_reauth);
        let active: Vec<Profile> = all
            .into_iter()
            .filter(|p| {
                if !p.is_active {
                    return false;
                }
                match provider_type {
                    "deepseek" => p
                        .token
                        .as_deref()
                        .map(|s| !s.trim().is_empty())
                        .unwrap_or(false),
                    "gemini" | "metaai" => p
                        .cookie
                        .as_deref()
                        .map(|s| !s.trim().is_empty())
                        .unwrap_or(false),
                    _ => true,
                }
            })
            .collect();
        if active.is_empty() && needs_reauth {
            return Err(LoadBalancerError::NeedsReauth);
        }
        Ok(active)
    }

    /// Select an active profile using sticky session affinity or Round-Robin,
    /// skipping profiles in cooldown.
    pub fn select_profile(
        &self,
        db: &Database,
        provider_type: &str,
        session_data: Option<&mut Map<String, Value>>,
    ) -> Result<(Profile, bool), LoadBalancerError> {
        self.select_profile_excluding(db, provider_type, session_data, &[])
    }

    /// Select an active profile while skipping `excluded_ids` (already failed in this request)
    /// and respecting temporary cooldowns even if no other profile is available.
    pub fn select_profile_excluding(
        &self,
        db: &Database,
        provider_type: &str,
        session_data: Option<&mut Map<String, Value>>,
        excluded_ids: &[String],
    ) -> Result<(Profile, bool), LoadBalancerError> {
        let active_profiles = self.get_active_profiles(db, provider_type)?;
        let now = Instant::now();
        let mut cooldowns = self.cooldowns.lock().unwrap_or_else(|e| e.into_inner());
        cooldowns.retain(|_, cooldown| {
            cooldown.is_active(now)
                || (cooldown.rate_limit_failures > 0
                    && now.saturating_duration_since(cooldown.started_at)
                        < Duration::from_secs(3600))
        });
        if let Some(cooldown) = cooldowns.get(&CooldownKey::Provider(provider_type.to_owned())) {
            if cooldown.is_active(now) {
                return Err(LoadBalancerError::RateLimited(cooldown.remaining(now)));
            }
        }

        let pool: Vec<&Profile> = active_profiles
            .iter()
            .filter(|p| !excluded_ids.contains(&p.id))
            .filter(|profile| {
                !cooldowns
                    .get(&CooldownKey::Profile(profile.id.clone()))
                    .is_some_and(|cooldown| cooldown.is_active(now))
            })
            .collect();
        if pool.is_empty() {
            if let Some(wait) = active_profiles
                .iter()
                .filter_map(|profile| cooldowns.get(&CooldownKey::Profile(profile.id.clone())))
                .filter(|cooldown| cooldown.rate_limit_failures > 0 && cooldown.is_active(now))
                .map(|cooldown| cooldown.remaining(now))
                .min()
            {
                return Err(LoadBalancerError::RateLimited(wait));
            }
            if active_profiles
                .iter()
                .any(|profile| !excluded_ids.contains(&profile.id))
            {
                return Err(LoadBalancerError::CoolingDown);
            }
            return Err(LoadBalancerError::NoActiveProfile(
                provider_type.to_string(),
            ));
        }

        if let Some(ref sdata) = session_data {
            if let Some(sticky_pid) = sdata.get("profile_id").and_then(|v| v.as_str()) {
                if let Some(found) = pool.iter().find(|p| p.id == sticky_pid) {
                    return Ok(((*found).clone(), true));
                }
            }
        }

        let mut indices = self.indices.lock().unwrap_or_else(|e| e.into_inner());
        let current = *indices.get(provider_type).unwrap_or(&0);
        let idx = current % pool.len();
        let selected = pool[idx].clone();
        indices.insert(provider_type.to_string(), (idx + 1) % pool.len());

        if let Some(sdata) = session_data {
            sdata.insert("profile_id".to_string(), Value::String(selected.id.clone()));
        }

        Ok((selected, false))
    }

    pub fn cool_down_profile(&self, profile_id: &str) {
        self.set_cooldown(CooldownKey::Profile(profile_id.to_owned()), None, false);
    }

    pub fn handle_rate_limit(
        &self,
        provider_id: &str,
        profile_id: &str,
        scope: crate::providers::RateLimitScope,
        retry_after: Option<Duration>,
    ) -> Duration {
        let key = match scope {
            crate::providers::RateLimitScope::Profile => {
                CooldownKey::Profile(profile_id.to_owned())
            }
            crate::providers::RateLimitScope::Provider => {
                CooldownKey::Provider(provider_id.to_owned())
            }
        };
        self.set_cooldown(key, retry_after, true)
    }

    fn set_cooldown(
        &self,
        key: CooldownKey,
        retry_after: Option<Duration>,
        rate_limited: bool,
    ) -> Duration {
        use std::collections::hash_map::Entry;
        let mut cooldowns = self.cooldowns.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let entry = match cooldowns.entry(key) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(Cooldown {
                started_at: now,
                delay: Duration::ZERO,
                rate_limit_failures: 0,
            }),
        };
        let remaining = entry.remaining(now);
        if rate_limited && !entry.is_active(now) {
            entry.rate_limit_failures = entry.rate_limit_failures.saturating_add(1);
        } else if rate_limited && entry.rate_limit_failures == 0 {
            entry.rate_limit_failures = 1;
        }
        let delay = retry_after.unwrap_or_else(|| {
            let factor = 1 << entry.rate_limit_failures.saturating_sub(1).min(4);
            let delay = (RATE_LIMIT_COOLDOWN * factor).min(Duration::from_secs(120));
            if rate_limited {
                delay + Duration::from_millis(u64::from(uuid::Uuid::new_v4().as_bytes()[0]) * 4)
            } else {
                RATE_LIMIT_COOLDOWN
            }
        });
        entry.delay = remaining.max(delay);
        entry.started_at = now;
        entry.delay
    }

    pub fn record_success(&self, provider_id: &str, profile_id: &str) {
        let now = Instant::now();
        let mut cooldowns = self.cooldowns.lock().unwrap_or_else(|e| e.into_inner());
        for key in [
            CooldownKey::Profile(profile_id.to_owned()),
            CooldownKey::Provider(provider_id.to_owned()),
        ] {
            if cooldowns
                .get(&key)
                .is_some_and(|cooldown| !cooldown.is_active(now))
            {
                cooldowns.remove(&key);
            }
        }
    }

    pub fn is_auth_failure(err: &str) -> bool {
        Self::is_auth_failure_for(ProviderErrorPolicy::default(), err)
    }

    pub fn is_auth_failure_for(policy: ProviderErrorPolicy, err: &str) -> bool {
        let msg = err.to_lowercase();
        let generic_non_auth = [
            "rate limit",
            "rate_limit",
            "too many requests",
            "too_many_requests",
            "challenge",
            "pow",
        ];
        if generic_non_auth.iter().any(|kw| msg.contains(kw))
            || policy.cooldown_keywords.iter().any(|kw| msg.contains(kw))
            || policy
                .non_retryable_keywords
                .iter()
                .any(|kw| msg.contains(kw))
        {
            return false;
        }

        let generic_auth = ["unauthorized", "unauthenticated"];
        if generic_auth.iter().any(|kw| msg.contains(kw))
            || policy
                .auth_failure_keywords
                .iter()
                .any(|kw| msg.contains(kw))
        {
            return true;
        }

        auth_401_regex().is_match(&msg)
    }

    pub fn is_retryable_error(err: &str) -> bool {
        Self::is_retryable_error_for(ProviderErrorPolicy::default(), err)
    }

    pub fn is_retryable_error_for(policy: ProviderErrorPolicy, err: &str) -> bool {
        let msg = err.to_lowercase();
        if policy
            .non_retryable_keywords
            .iter()
            .any(|kw| msg.contains(kw))
        {
            return false;
        }
        let generic_retryable = [
            "unauthorized",
            "unauthenticated",
            "rate limit",
            "rate_limit",
            "too many requests",
            "too_many_requests",
        ];
        if generic_retryable.iter().any(|kw| msg.contains(kw))
            || policy.cooldown_keywords.iter().any(|kw| msg.contains(kw))
            || policy
                .auth_failure_keywords
                .iter()
                .any(|kw| msg.contains(kw))
        {
            return true;
        }
        retryable_status_regex().is_match(&msg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_failure_classification_matches_python() {
        let ds_policy = crate::providers::ProviderErrorPolicy {
            cooldown_keywords: &["\"code\":40003", "invalid_token", "too frequent"],
            auth_failure_keywords: &["invalid token"],
            non_retryable_keywords: &[],
        };
        let gm_policy = crate::providers::ProviderErrorPolicy {
            cooldown_keywords: &["40300", "missing_header"],
            auth_failure_keywords: &["invalid cookie"],
            non_retryable_keywords: &["session is not authenticated"],
        };

        assert!(ProfileLoadBalancer::is_auth_failure(
            "HTTP 401 Unauthorized"
        ));
        assert!(ProfileLoadBalancer::is_auth_failure_for(
            gm_policy,
            "invalid cookie"
        ));
        assert!(!ProfileLoadBalancer::is_auth_failure_for(
            ds_policy,
            r#"create_chat_session error: {"code":40003,"data":null,"msg":"INVALID_TOKEN"}"#
        ));
        assert!(ProfileLoadBalancer::is_retryable_error_for(
            ds_policy,
            r#"provider error: create_chat_session error: {"code":40003,"data":null,"msg":"INVALID_TOKEN"}"#
        ));
        assert!(!ProfileLoadBalancer::is_auth_failure(
            "429 Too Many Requests"
        ));
        assert!(!ProfileLoadBalancer::is_auth_failure_for(
            gm_policy,
            "Session is not authenticated"
        ));
        assert!(!ProfileLoadBalancer::is_retryable_error_for(
            gm_policy,
            "Session is not authenticated"
        ));
        assert!(!ProfileLoadBalancer::is_auth_failure_for(
            gm_policy,
            "40300 missing_header"
        ));
        assert!(ProfileLoadBalancer::is_retryable_error_for(
            gm_policy,
            "40300 missing_header"
        ));
    }

    fn open_temp_db(name: &str) -> Database {
        let mut path = std::env::temp_dir();
        path.push(format!("web2ai_lb_{name}_{}.db", uuid::Uuid::new_v4()));
        Database::open(&path).expect("open temp db")
    }

    fn add_deepseek_profile(db: &Database, name: &str, token: &str) -> Profile {
        db.create_profile(crate::db::CreateProfileInput {
            provider_type: "deepseek".to_string(),
            name: name.to_string(),
            token: Some(token.to_string()),
            cookie: None,
            is_active: Some(true),
        })
        .unwrap()
    }

    #[test]
    fn cooldown_skips_rate_limited_profile_when_healthy_exists() {
        let db = open_temp_db("cooldown");
        let p1 = add_deepseek_profile(&db, "p1", "tok1");
        let p2 = add_deepseek_profile(&db, "p2", "tok2");

        let lb = ProfileLoadBalancer::new();
        lb.cool_down_profile(&p1.id);

        for _ in 0..3 {
            let (chosen, _) = lb.select_profile(&db, "deepseek", None).unwrap();
            assert_eq!(chosen.id, p2.id);
        }
    }

    #[test]
    fn single_profile_waits_for_cooldown() {
        let db = open_temp_db("single");
        let p1 = add_deepseek_profile(&db, "only", "tok1");

        let lb = ProfileLoadBalancer::new();
        lb.cool_down_profile(&p1.id);

        assert!(matches!(
            lb.select_profile(&db, "deepseek", None),
            Err(LoadBalancerError::CoolingDown)
        ));
    }

    #[test]
    fn rate_limit_uses_upstream_delay_and_resets_local_backoff_after_a_success() {
        let lb = ProfileLoadBalancer::new();
        let record_limit = |delay| {
            lb.handle_rate_limit(
                "deepseek",
                "p1",
                crate::providers::RateLimitScope::Profile,
                delay,
            )
        };
        let expire = || {
            let mut cooldowns = lb.cooldowns.lock().unwrap();
            let cooldown = cooldowns
                .get_mut(&CooldownKey::Profile("p1".into()))
                .unwrap();
            cooldown.started_at -= cooldown.delay;
        };
        assert_eq!(
            record_limit(Some(Duration::from_secs(31))),
            Duration::from_secs(31)
        );
        expire();
        assert!((Duration::from_secs(20)..=Duration::from_secs(22)).contains(&record_limit(None)));
        expire();
        lb.record_success("deepseek", "p1");
        assert!((Duration::from_secs(10)..=Duration::from_secs(12)).contains(&record_limit(None)));
    }

    #[test]
    fn select_profile_excluding_avoids_attempted_profiles() {
        let db = open_temp_db("exclude");
        let p1 = add_deepseek_profile(&db, "p1", "tok1");
        let p2 = add_deepseek_profile(&db, "p2", "tok2");

        let lb = ProfileLoadBalancer::new();
        let (chosen, _) = lb
            .select_profile_excluding(&db, "deepseek", None, &[p1.id.clone()])
            .unwrap();
        assert_eq!(chosen.id, p2.id);

        let err = lb
            .select_profile_excluding(&db, "deepseek", None, &[p1.id, p2.id])
            .unwrap_err();
        assert!(matches!(err, LoadBalancerError::NoActiveProfile(_)));
    }
}
