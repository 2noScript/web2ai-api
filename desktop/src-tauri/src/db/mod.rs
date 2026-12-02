use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

use chrono::Utc;
use diesel::connection::SimpleConnection;
use diesel::prelude::*;
use diesel::sqlite::SqliteConnection;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

type HmacSha256 = Hmac<Sha256>;

diesel::table! {
    sessions (api_key_hash, session_id) {
        session_id -> Text,
        data -> Text,
        last_used -> Double,
        api_key_hash -> Text,
        created_at -> Double,
    }
}

diesel::table! {
    assistant_cache (api_key_hash, hash_key) {
        hash_key -> Text,
        api_key_hash -> Text,
        session_id -> Text,
        last_used -> Double,
    }
}

diesel::table! {
    profiles (id) {
        id -> Text,
        #[sql_name = "type"]
        provider_type -> Text,
        name -> Text,
        token -> Nullable<Text>,
        cookie -> Nullable<Text>,
        is_active -> Integer,
        needs_reauth -> Integer,
        credential_version -> Text,
        total_requests -> Integer,
        request_counts -> Text,
        created_at -> Text,
        updated_at -> Text,
    }
}

diesel::table! {
    api_keys (key) {
        key -> Text,
        name -> Text,
        is_active -> Integer,
        created_at -> Text,
        last_used -> Text,
    }
}

diesel::table! {
    system_settings (key) {
        key -> Text,
        value -> Text,
    }
}

diesel::table! {
    pet_sessions (session_id) {
        session_id -> Text,
        title -> Text,
        model -> Text,
        created_at -> Text,
        updated_at -> Text,
    }
}

diesel::table! {
    pet_messages (id) {
        id -> Integer,
        session_id -> Text,
        role -> Text,
        content -> Text,
        created_at -> Text,
    }
}

diesel::table! {
    gateway_logs (id) {
        id -> Text,
        timestamp -> Text,
        endpoint -> Text,
        model -> Text,
        status_code -> Integer,
        latency_ms -> BigInt,
        stream -> Integer,
        error -> Nullable<Text>,
    }
}

#[derive(Debug, Error)]
pub enum DbError {
    #[error("sqlite connection error: {0}")]
    Connection(#[from] diesel::ConnectionError),
    #[error("sqlite query error: {0}")]
    Query(#[from] diesel::result::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("database lock poisoned")]
    Lock,
}

#[derive(Debug, Clone, Queryable, Selectable)]
#[diesel(table_name = profiles, check_for_backend(diesel::sqlite::Sqlite))]
struct ProfileRow {
    id: String,
    provider_type: String,
    name: String,
    token: Option<String>,
    cookie: Option<String>,
    is_active: i32,
    needs_reauth: i32,
    credential_version: String,
    total_requests: i32,
    request_counts: String,
    created_at: String,
    updated_at: String,
}

#[derive(Debug, Insertable)]
#[diesel(table_name = profiles, check_for_backend(diesel::sqlite::Sqlite))]
struct NewProfileRow<'a> {
    id: &'a str,
    provider_type: &'a str,
    name: &'a str,
    token: Option<&'a str>,
    cookie: Option<&'a str>,
    is_active: i32,
    total_requests: i32,
    request_counts: &'a str,
    created_at: &'a str,
    updated_at: &'a str,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Profile {
    pub id: String,
    #[serde(rename = "type")]
    pub provider_type: String,
    pub name: String,
    pub token: Option<String>,
    pub cookie: Option<String>,
    pub is_active: bool,
    #[serde(default)]
    pub needs_reauth: bool,
    #[serde(skip)]
    pub credential_version: String,
    pub total_requests: i32,
    pub request_counts: HashMap<String, HashMap<String, i64>>,
    pub created_at: String,
    pub updated_at: String,
}

impl From<ProfileRow> for Profile {
    fn from(row: ProfileRow) -> Self {
        let request_counts = serde_json::from_str(&row.request_counts).unwrap_or_default();
        Self {
            id: row.id,
            provider_type: row.provider_type,
            name: row.name,
            token: row.token,
            cookie: row.cookie,
            is_active: row.is_active != 0 && row.needs_reauth == 0,
            needs_reauth: row.needs_reauth != 0,
            credential_version: row.credential_version,
            total_requests: row.total_requests,
            request_counts,
            created_at: row.created_at,
            updated_at: row.updated_at,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateProfileInput {
    #[serde(rename = "type")]
    pub provider_type: String,
    pub name: String,
    pub token: Option<String>,
    pub cookie: Option<String>,
    pub is_active: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpdateProfileInput {
    pub name: Option<String>,
    pub token: Option<String>,
    pub cookie: Option<String>,
    pub is_active: Option<bool>,
}

#[derive(Debug, Clone, Queryable, Selectable)]
#[diesel(table_name = api_keys, check_for_backend(diesel::sqlite::Sqlite))]
struct ApiKeyRow {
    key: String,
    name: String,
    is_active: i32,
    created_at: String,
    last_used: String,
}

#[derive(Debug, Insertable)]
#[diesel(table_name = api_keys, check_for_backend(diesel::sqlite::Sqlite))]
struct NewApiKeyRow<'a> {
    key: &'a str,
    name: &'a str,
    is_active: i32,
    created_at: &'a str,
    last_used: &'a str,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiKey {
    pub key: String,
    pub name: String,
    pub is_active: bool,
    pub created_at: String,
    pub last_used: String,
}

impl From<ApiKeyRow> for ApiKey {
    fn from(row: ApiKeyRow) -> Self {
        Self {
            key: row.key,
            name: row.name,
            is_active: row.is_active != 0,
            created_at: row.created_at,
            last_used: row.last_used,
        }
    }
}

pub struct Database {
    conn: Mutex<SqliteConnection>,
}

impl Database {
    pub fn open(db_path: &Path) -> Result<Self, DbError> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let url = db_path.to_string_lossy().to_string();
        let mut conn = SqliteConnection::establish(&url)?;

        conn.batch_execute(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA busy_timeout = 5000;
            PRAGMA synchronous = NORMAL;
            PRAGMA foreign_keys = ON;

            CREATE TABLE IF NOT EXISTS sessions (
                session_id TEXT PRIMARY KEY,
                data TEXT NOT NULL DEFAULT '{}',
                last_used REAL NOT NULL,
                api_key_hash TEXT,
                created_at REAL NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_sessions_last_used ON sessions(last_used);
            CREATE INDEX IF NOT EXISTS idx_sessions_api_key_hash ON sessions(api_key_hash);

            CREATE TABLE IF NOT EXISTS assistant_cache (
                hash_key TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                last_used REAL NOT NULL,
                FOREIGN KEY(session_id) REFERENCES sessions(session_id) ON DELETE CASCADE
            );
            CREATE INDEX IF NOT EXISTS idx_assistant_cache_last_used ON assistant_cache(last_used);

            CREATE TABLE IF NOT EXISTS profiles (
                id TEXT PRIMARY KEY,
                type TEXT NOT NULL,
                name TEXT NOT NULL,
                token TEXT,
                cookie TEXT,
                is_active INTEGER NOT NULL DEFAULT 1,
                needs_reauth INTEGER NOT NULL DEFAULT 0,
                credential_version TEXT NOT NULL DEFAULT '',
                total_requests INTEGER NOT NULL DEFAULT 0,
                request_counts TEXT NOT NULL DEFAULT '{}',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_profiles_type ON profiles(type);

            CREATE TABLE IF NOT EXISTS api_keys (
                key TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                is_active INTEGER NOT NULL DEFAULT 1,
                created_at TEXT NOT NULL,
                last_used TEXT NOT NULL DEFAULT ''
            );

            CREATE TABLE IF NOT EXISTS system_settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS pet_sessions (
                session_id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                model TEXT NOT NULL DEFAULT '',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_pet_sessions_updated_at ON pet_sessions(updated_at);

            CREATE TABLE IF NOT EXISTS pet_messages (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL,
                role TEXT NOT NULL,
                content TEXT NOT NULL,
                created_at TEXT NOT NULL,
                FOREIGN KEY(session_id) REFERENCES pet_sessions(session_id) ON DELETE CASCADE
            );
            CREATE INDEX IF NOT EXISTS idx_pet_messages_session_id ON pet_messages(session_id, id);

            CREATE TABLE IF NOT EXISTS gateway_logs (
                id TEXT PRIMARY KEY,
                timestamp TEXT NOT NULL,
                endpoint TEXT NOT NULL,
                model TEXT NOT NULL,
                status_code INTEGER NOT NULL,
                latency_ms INTEGER NOT NULL,
                stream INTEGER NOT NULL DEFAULT 0,
                error TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_gateway_logs_timestamp ON gateway_logs(timestamp DESC);
            ",
        )?;

        Self::migrate_session_ownership(&mut conn)?;
        conn.immediate_transaction(|conn| -> Result<(), DbError> {
            #[derive(QueryableByName)]
            struct ColumnCount {
                #[diesel(sql_type = diesel::sql_types::BigInt)]
                count: i64,
            }
            let columns = diesel::sql_query(
                "SELECT COUNT(*) AS count FROM pragma_table_info('profiles')
                WHERE name IN ('needs_reauth', 'credential_version')",
            )
            .get_result::<ColumnCount>(conn)?;
            if columns.count == 0 {
                conn.batch_execute(
                    "ALTER TABLE profiles ADD COLUMN needs_reauth INTEGER NOT NULL DEFAULT 0;
                     ALTER TABLE profiles ADD COLUMN credential_version TEXT NOT NULL DEFAULT '';",
                )?;
            }
            Ok(())
        })?;

        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn migrate_session_ownership(conn: &mut SqliteConnection) -> Result<(), DbError> {
        #[derive(QueryableByName)]
        struct PrimaryKeyPosition {
            #[diesel(sql_type = diesel::sql_types::Integer)]
            pk: i32,
        }

        conn.immediate_transaction(|conn| {
            let owner = diesel::sql_query(
                "SELECT pk FROM pragma_table_info('sessions') WHERE name = 'api_key_hash'",
            )
            .get_result::<PrimaryKeyPosition>(conn)?;
            if owner.pk != 0 {
                return Ok(());
            }

            conn.batch_execute(
                "CREATE TABLE sessions_owned (
                    session_id TEXT NOT NULL,
                    data TEXT NOT NULL DEFAULT '{}',
                    last_used REAL NOT NULL,
                    api_key_hash TEXT NOT NULL,
                    created_at REAL NOT NULL,
                    PRIMARY KEY (api_key_hash, session_id)
                );
                INSERT INTO sessions_owned
                    SELECT session_id, data, last_used, COALESCE(api_key_hash, ''), created_at
                    FROM sessions;
                CREATE TABLE assistant_cache_owned (
                    hash_key TEXT NOT NULL,
                    api_key_hash TEXT NOT NULL,
                    session_id TEXT NOT NULL,
                    last_used REAL NOT NULL,
                    PRIMARY KEY (api_key_hash, hash_key),
                    FOREIGN KEY (api_key_hash, session_id)
                        REFERENCES sessions_owned(api_key_hash, session_id) ON DELETE CASCADE
                );
                INSERT INTO assistant_cache_owned
                    SELECT cache.hash_key, session.api_key_hash, cache.session_id, cache.last_used
                    FROM assistant_cache cache JOIN sessions_owned session USING (session_id);
                DROP TABLE assistant_cache;
                DROP TABLE sessions;
                ALTER TABLE sessions_owned RENAME TO sessions;
                ALTER TABLE assistant_cache_owned RENAME TO assistant_cache;
                CREATE INDEX idx_sessions_last_used ON sessions(last_used);
                CREATE INDEX idx_sessions_api_key_hash ON sessions(api_key_hash);
                CREATE INDEX idx_assistant_cache_last_used ON assistant_cache(last_used);",
            )?;
            Ok(())
        })
    }

    pub fn list_profiles(&self) -> Result<Vec<Profile>, DbError> {
        let mut conn = self.conn.lock().map_err(|_| DbError::Lock)?;
        let rows = profiles::table
            .order(profiles::created_at.desc())
            .select(ProfileRow::as_select())
            .load(&mut *conn)?;
        Ok(rows.into_iter().map(Profile::from).collect())
    }

    pub fn list_profiles_by_type(&self, provider_type: &str) -> Result<Vec<Profile>, DbError> {
        let mut conn = self.conn.lock().map_err(|_| DbError::Lock)?;
        let rows = profiles::table
            .filter(profiles::provider_type.eq(provider_type))
            .order(profiles::created_at.desc())
            .select(ProfileRow::as_select())
            .load(&mut *conn)?;
        Ok(rows.into_iter().map(Profile::from).collect())
    }

    pub fn get_profile(&self, id: &str) -> Result<Option<Profile>, DbError> {
        let mut conn = self.conn.lock().map_err(|_| DbError::Lock)?;
        let row = profiles::table
            .find(id)
            .select(ProfileRow::as_select())
            .first(&mut *conn)
            .optional()?;
        Ok(row.map(Profile::from))
    }

    pub fn mark_profile_needs_reauth(
        &self,
        id: &str,
        credential_version: &str,
    ) -> Result<(), DbError> {
        let mut conn = self.conn.lock().map_err(|_| DbError::Lock)?;
        let now = Utc::now().to_rfc3339();
        diesel::update(
            profiles::table
                .find(id)
                .filter(profiles::credential_version.eq(credential_version)),
        )
        .set((profiles::needs_reauth.eq(1), profiles::updated_at.eq(&now)))
        .execute(&mut *conn)?;
        Ok(())
    }

    pub fn record_profile_request(&self, id: &str) -> Result<(), DbError> {
        let mut conn = self.conn.lock().map_err(|_| DbError::Lock)?;
        let row = profiles::table
            .find(id)
            .select(ProfileRow::as_select())
            .first(&mut *conn)
            .optional()?;
        let Some(existing) = row else {
            return Ok(());
        };
        let mut counts: HashMap<String, HashMap<String, i64>> =
            serde_json::from_str(&existing.request_counts).unwrap_or_default();
        let now = Utc::now();
        let date_str = now.format("%Y-%m-%d").to_string();
        let hour_str = now.format("%H").to_string();
        let day_map = counts.entry(date_str).or_default();
        *day_map.entry(hour_str).or_insert(0) += 1;
        let counts_json = serde_json::to_string(&counts).unwrap_or_else(|_| "{}".to_string());
        let now_str = now.to_rfc3339();

        diesel::update(profiles::table.find(id))
            .set((
                profiles::total_requests.eq(existing.total_requests + 1),
                profiles::request_counts.eq(&counts_json),
                profiles::updated_at.eq(&now_str),
            ))
            .execute(&mut *conn)?;
        Ok(())
    }

    pub fn create_profile(&self, input: CreateProfileInput) -> Result<Profile, DbError> {
        let mut conn = self.conn.lock().map_err(|_| DbError::Lock)?;
        let now = Utc::now().to_rfc3339();
        let id = uuid::Uuid::new_v4().to_string();
        let is_active = if input.is_active.unwrap_or(true) {
            1
        } else {
            0
        };

        let row = NewProfileRow {
            id: &id,
            provider_type: &input.provider_type,
            name: &input.name,
            token: input.token.as_deref(),
            cookie: input.cookie.as_deref(),
            is_active,
            total_requests: 0,
            request_counts: "{}",
            created_at: &now,
            updated_at: &now,
        };

        diesel::insert_into(profiles::table)
            .values(&row)
            .execute(&mut *conn)?;

        let inserted = profiles::table
            .find(&id)
            .select(ProfileRow::as_select())
            .first(&mut *conn)?;
        Ok(Profile::from(inserted))
    }

    pub fn update_profile(&self, id: &str, input: UpdateProfileInput) -> Result<Profile, DbError> {
        let mut conn = self.conn.lock().map_err(|_| DbError::Lock)?;
        let existing = profiles::table
            .find(id)
            .select(ProfileRow::as_select())
            .first(&mut *conn)?;

        let now = Utc::now().to_rfc3339();
        let name = input.name.unwrap_or(existing.name);
        let token = input.token.or(existing.token.clone());
        let cookie = input.cookie.or(existing.cookie.clone());
        let (old_secret, new_secret) = match existing.provider_type.as_str() {
            "deepseek" => (existing.token.as_deref(), token.as_deref()),
            _ => (existing.cookie.as_deref(), cookie.as_deref()),
        };
        let (needs_reauth, credential_version) = if old_secret != new_secret {
            let needs_reauth = if new_secret.is_some_and(|secret| !secret.trim().is_empty()) {
                0
            } else {
                existing.needs_reauth
            };
            (needs_reauth, uuid::Uuid::new_v4().to_string())
        } else {
            (existing.needs_reauth, existing.credential_version)
        };
        let is_active = input
            .is_active
            .map(|v| if v { 1 } else { 0 })
            .unwrap_or(existing.is_active);

        diesel::update(profiles::table.find(id))
            .set((
                profiles::name.eq(&name),
                profiles::token.eq(&token),
                profiles::cookie.eq(&cookie),
                profiles::is_active.eq(is_active),
                profiles::needs_reauth.eq(needs_reauth),
                profiles::credential_version.eq(&credential_version),
                profiles::updated_at.eq(&now),
            ))
            .execute(&mut *conn)?;

        let updated = profiles::table
            .find(id)
            .select(ProfileRow::as_select())
            .first(&mut *conn)?;
        Ok(Profile::from(updated))
    }

    pub fn delete_profile(&self, id: &str) -> Result<usize, DbError> {
        let mut conn = self.conn.lock().map_err(|_| DbError::Lock)?;
        Ok(diesel::delete(profiles::table.find(id)).execute(&mut *conn)?)
    }

    pub fn list_api_keys(&self) -> Result<Vec<ApiKey>, DbError> {
        let mut conn = self.conn.lock().map_err(|_| DbError::Lock)?;
        let rows = api_keys::table
            .order(api_keys::created_at.desc())
            .select(ApiKeyRow::as_select())
            .load(&mut *conn)?;
        Ok(rows.into_iter().map(ApiKey::from).collect())
    }

    pub fn create_api_key(&self, name: &str) -> Result<ApiKey, DbError> {
        let mut conn = self.conn.lock().map_err(|_| DbError::Lock)?;
        let machine_id = Self::get_or_create_machine_id_locked(&mut conn)?;
        let key_id = &uuid::Uuid::new_v4().simple().to_string()[..6];
        let mid_prefix = &machine_id[..machine_id.len().min(8)];
        let crc = Self::compute_key_crc(mid_prefix, key_id);
        let key = format!("sk-{mid_prefix}-{key_id}-{crc}");

        let resolved_name = if name.trim().is_empty() {
            let count: i64 = api_keys::table.count().get_result(&mut *conn)?;
            format!("Key {}", count + 1)
        } else {
            name.trim().to_string()
        };

        let now = Utc::now().format("%Y-%m-%dT%H:%M:%S").to_string();
        let row = NewApiKeyRow {
            key: &key,
            name: &resolved_name,
            is_active: 1,
            created_at: &now,
            last_used: "",
        };

        diesel::replace_into(api_keys::table)
            .values(&row)
            .execute(&mut *conn)?;

        let inserted = api_keys::table
            .find(&key)
            .select(ApiKeyRow::as_select())
            .first(&mut *conn)?;
        Ok(ApiKey::from(inserted))
    }

    pub fn validate_api_key(&self, key: &str) -> Result<bool, DbError> {
        let parts: Vec<&str> = key.split('-').collect();
        if parts.len() < 2 || parts[0] != "sk" {
            return Ok(false);
        }

        let mut conn = self.conn.lock().map_err(|_| DbError::Lock)?;
        let row = api_keys::table
            .find(key)
            .select(ApiKeyRow::as_select())
            .first(&mut *conn)
            .optional()?;
        let Some(row) = row else {
            return Ok(false);
        };
        if row.is_active == 0 {
            return Ok(false);
        }

        if parts.len() == 4 {
            let machine_id = Self::get_or_create_machine_id_locked(&mut conn)?;
            let mid_prefix = &machine_id[..machine_id.len().min(8)];
            let expected_crc = Self::compute_key_crc(mid_prefix, parts[2]);
            if parts[3] != expected_crc {
                return Ok(false);
            }
        }

        let now = Utc::now().format("%Y-%m-%dT%H:%M:%S").to_string();
        let _ = diesel::update(api_keys::table.find(key))
            .set(api_keys::last_used.eq(&now))
            .execute(&mut *conn);
        Ok(true)
    }

    pub fn revoke_api_key(&self, key: &str) -> Result<bool, DbError> {
        let mut conn = self.conn.lock().map_err(|_| DbError::Lock)?;
        let affected = diesel::update(api_keys::table.find(key))
            .set(api_keys::is_active.eq(0))
            .execute(&mut *conn)?;
        Ok(affected > 0)
    }

    pub fn rename_api_key(&self, key: &str, name: &str) -> Result<bool, DbError> {
        let mut conn = self.conn.lock().map_err(|_| DbError::Lock)?;
        let affected = diesel::update(api_keys::table.find(key))
            .set(api_keys::name.eq(name.trim()))
            .execute(&mut *conn)?;
        Ok(affected > 0)
    }

    pub fn delete_api_key(&self, key: &str) -> Result<usize, DbError> {
        let mut conn = self.conn.lock().map_err(|_| DbError::Lock)?;
        Ok(diesel::delete(api_keys::table.find(key)).execute(&mut *conn)?)
    }

    pub fn get_api_key_hash(api_key: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(api_key.as_bytes());
        let res = hex::encode(hasher.finalize());
        res[..16].to_string()
    }

    fn compute_key_crc(mid_prefix: &str, key_id: &str) -> String {
        let secret = std::env::var("API_KEY_SECRET")
            .unwrap_or_else(|_| "unofficial-api-key-secret".to_string());
        let mut mac =
            HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key length");
        mac.update(format!("{mid_prefix}{key_id}").as_bytes());
        let result = hex::encode(mac.finalize().into_bytes());
        result[..8].to_string()
    }

    fn get_or_create_machine_id_locked(conn: &mut SqliteConnection) -> Result<String, DbError> {
        if let Some(existing) = system_settings::table
            .find("machine_id")
            .select(system_settings::value)
            .first::<String>(conn)
            .optional()?
        {
            if !existing.is_empty() {
                return Ok(existing);
            }
        }

        let mut hasher = Sha256::new();
        hasher.update(uuid::Uuid::new_v4().as_bytes());
        hasher.update(Utc::now().timestamp_nanos_opt().unwrap_or(0).to_le_bytes());
        let machine_id = hex::encode(hasher.finalize())[..16].to_string();
        diesel::replace_into(system_settings::table)
            .values((
                system_settings::key.eq("machine_id"),
                system_settings::value.eq(&machine_id),
            ))
            .execute(conn)?;
        Ok(machine_id)
    }

    pub fn get_session_data(
        &self,
        session_id: &str,
        api_key_hash: Option<&str>,
    ) -> Result<Option<serde_json::Map<String, serde_json::Value>>, DbError> {
        let mut conn = self.conn.lock().map_err(|_| DbError::Lock)?;
        let raw = sessions::table
            .find((api_key_hash.unwrap_or_default(), session_id))
            .select(sessions::data)
            .first::<String>(&mut *conn)
            .optional()?;
        Ok(raw.and_then(|s| serde_json::from_str(&s).ok()))
    }

    pub fn save_session_data(
        &self,
        session_id: &str,
        data: &serde_json::Map<String, serde_json::Value>,
        api_key_hash: Option<&str>,
    ) -> Result<(), DbError> {
        let mut conn = self.conn.lock().map_err(|_| DbError::Lock)?;
        let now = Utc::now().timestamp_millis() as f64 / 1000.0;
        let data_str = serde_json::to_string(data).unwrap_or_else(|_| "{}".to_string());
        diesel::insert_into(sessions::table)
            .values((
                sessions::session_id.eq(session_id),
                sessions::data.eq(&data_str),
                sessions::last_used.eq(now),
                sessions::api_key_hash.eq(api_key_hash.unwrap_or_default()),
                sessions::created_at.eq(now),
            ))
            .on_conflict((sessions::api_key_hash, sessions::session_id))
            .do_update()
            .set((sessions::data.eq(&data_str), sessions::last_used.eq(now)))
            .execute(&mut *conn)?;
        Ok(())
    }

    pub fn cleanup_expired_sessions(&self, ttl_days: i64) -> Result<usize, DbError> {
        if ttl_days <= 0 {
            return Ok(0);
        }
        let mut conn = self.conn.lock().map_err(|_| DbError::Lock)?;
        let cutoff = (Utc::now().timestamp_millis() as f64 / 1000.0) - (ttl_days as f64 * 86400.0);
        let deleted = diesel::delete(sessions::table.filter(sessions::last_used.lt(cutoff)))
            .execute(&mut *conn)?;
        Ok(deleted)
    }

    pub fn lookup_assistant_hash(
        &self,
        hash_key: &str,
        api_key_hash: &str,
    ) -> Result<Option<String>, DbError> {
        let mut conn = self.conn.lock().map_err(|_| DbError::Lock)?;
        let sid = assistant_cache::table
            .find((api_key_hash, hash_key))
            .select(assistant_cache::session_id)
            .first::<String>(&mut *conn)
            .optional()?;
        Ok(sid)
    }

    pub fn save_assistant_hash(
        &self,
        hash_key: &str,
        session_id: &str,
        api_key_hash: &str,
    ) -> Result<(), DbError> {
        let mut conn = self.conn.lock().map_err(|_| DbError::Lock)?;
        let now = Utc::now().timestamp_millis() as f64 / 1000.0;
        diesel::replace_into(assistant_cache::table)
            .values((
                assistant_cache::hash_key.eq(hash_key),
                assistant_cache::api_key_hash.eq(api_key_hash),
                assistant_cache::session_id.eq(session_id),
                assistant_cache::last_used.eq(now),
            ))
            .execute(&mut *conn)?;
        Ok(())
    }

    pub fn get_setting(&self, key: &str) -> Result<Option<String>, DbError> {
        let mut conn = self.conn.lock().map_err(|_| DbError::Lock)?;
        let val = system_settings::table
            .find(key)
            .select(system_settings::value)
            .first::<String>(&mut *conn)
            .optional()?;
        Ok(val)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<(), DbError> {
        let mut conn = self.conn.lock().map_err(|_| DbError::Lock)?;
        diesel::replace_into(system_settings::table)
            .values((
                system_settings::key.eq(key),
                system_settings::value.eq(value),
            ))
            .execute(&mut *conn)?;
        Ok(())
    }

    pub fn get_pet_state(&self) -> Result<PetState, DbError> {
        let pet_api_key = self.ensure_pet_api_key()?;
        let mut conn = self.conn.lock().map_err(|_| DbError::Lock)?;
        let selected_pet_id = system_settings::table
            .find("pet_selected_id")
            .select(system_settings::value)
            .first::<String>(&mut *conn)
            .optional()?
            .unwrap_or_else(|| "fox".to_string());

        let sessions = pet_sessions::table
            .order(pet_sessions::updated_at.desc())
            .limit(30)
            .select(PetSession::as_select())
            .load::<PetSession>(&mut *conn)?;

        let saved_active = system_settings::table
            .find("pet_active_session_id")
            .select(system_settings::value)
            .first::<String>(&mut *conn)
            .optional()?;

        let active_session_id = saved_active
            .filter(|id| sessions.iter().any(|s| &s.session_id == id))
            .or_else(|| sessions.first().map(|s| s.session_id.clone()));

        let messages = if let Some(ref sid) = active_session_id {
            pet_messages::table
                .filter(pet_messages::session_id.eq(sid))
                .order(pet_messages::id.asc())
                .select(PetMessage::as_select())
                .load::<PetMessage>(&mut *conn)?
        } else {
            Vec::new()
        };

        let docked = system_settings::table
            .find("pet_docked")
            .select(system_settings::value)
            .first::<String>(&mut *conn)
            .optional()?
            .as_deref()
            == Some("true");

        Ok(PetState {
            selected_pet_id,
            pet_api_key,
            docked,
            active_session_id,
            sessions,
            messages,
        })
    }

    pub fn ensure_pet_api_key(&self) -> Result<String, DbError> {
        if let Some(existing) = self.get_setting("pet_api_key")? {
            if self.validate_api_key(&existing).unwrap_or(false) {
                return Ok(existing);
            }
        }
        let created = self.create_api_key("Desktop Pet (Built-in)")?;
        self.set_setting("pet_api_key", &created.key)?;
        Ok(created.key)
    }

    pub fn set_selected_pet(&self, pet_id: &str) -> Result<(), DbError> {
        self.set_setting("pet_selected_id", pet_id)
    }

    pub fn create_pet_session(
        &self,
        session_id: &str,
        title: &str,
        model: &str,
    ) -> Result<PetSession, DbError> {
        let mut conn = self.conn.lock().map_err(|_| DbError::Lock)?;
        let now = Utc::now().to_rfc3339();
        let existing = pet_sessions::table
            .find(session_id)
            .select(PetSession::as_select())
            .first::<PetSession>(&mut *conn)
            .optional()?;

        if let Some(session) = existing {
            diesel::replace_into(system_settings::table)
                .values((
                    system_settings::key.eq("pet_active_session_id"),
                    system_settings::value.eq(session_id),
                ))
                .execute(&mut *conn)?;
            return Ok(session);
        }

        let clean_title = if title.trim().is_empty() {
            "New Pet Chat"
        } else {
            title.trim()
        };
        diesel::insert_into(pet_sessions::table)
            .values(NewPetSessionRow {
                session_id,
                title: clean_title,
                model,
                created_at: &now,
                updated_at: &now,
            })
            .execute(&mut *conn)?;

        diesel::replace_into(system_settings::table)
            .values((
                system_settings::key.eq("pet_active_session_id"),
                system_settings::value.eq(session_id),
            ))
            .execute(&mut *conn)?;

        Ok(PetSession {
            session_id: session_id.to_string(),
            title: clean_title.to_string(),
            model: model.to_string(),
            created_at: now.clone(),
            updated_at: now,
        })
    }

    pub fn append_pet_message(
        &self,
        session_id: &str,
        title_if_new: &str,
        model: &str,
        role: &str,
        content: &str,
    ) -> Result<PetMessage, DbError> {
        let mut conn = self.conn.lock().map_err(|_| DbError::Lock)?;
        let now = Utc::now().to_rfc3339();

        let existing_title = pet_sessions::table
            .find(session_id)
            .select(pet_sessions::title)
            .first::<String>(&mut *conn)
            .optional()?;

        if existing_title.is_none() {
            let trimmed = title_if_new.trim();
            let title: String = if trimmed.is_empty() {
                "New Pet Chat".to_string()
            } else {
                trimmed.chars().take(48).collect()
            };
            diesel::insert_into(pet_sessions::table)
                .values(NewPetSessionRow {
                    session_id,
                    title: &title,
                    model,
                    created_at: &now,
                    updated_at: &now,
                })
                .execute(&mut *conn)?;
        } else {
            let current_title = existing_title.unwrap_or_default();
            let trimmed = title_if_new.trim();
            let should_auto_title = role == "user"
                && (current_title == "New chat" || current_title == "New Pet Chat")
                && !trimmed.is_empty()
                && trimmed != "New chat"
                && trimmed != "New Pet Chat";
            if should_auto_title {
                let next_title: String = trimmed.chars().take(48).collect();
                diesel::update(pet_sessions::table.find(session_id))
                    .set((
                        pet_sessions::title.eq(&next_title),
                        pet_sessions::updated_at.eq(&now),
                        pet_sessions::model.eq(model),
                    ))
                    .execute(&mut *conn)?;
            } else {
                diesel::update(pet_sessions::table.find(session_id))
                    .set((
                        pet_sessions::updated_at.eq(&now),
                        pet_sessions::model.eq(model),
                    ))
                    .execute(&mut *conn)?;
            }
        }

        diesel::insert_into(pet_messages::table)
            .values(NewPetMessageRow {
                session_id,
                role,
                content,
                created_at: &now,
            })
            .execute(&mut *conn)?;

        diesel::replace_into(system_settings::table)
            .values((
                system_settings::key.eq("pet_active_session_id"),
                system_settings::value.eq(session_id),
            ))
            .execute(&mut *conn)?;

        let msg = pet_messages::table
            .filter(pet_messages::session_id.eq(session_id))
            .order(pet_messages::id.desc())
            .select(PetMessage::as_select())
            .first::<PetMessage>(&mut *conn)?;

        Ok(msg)
    }

    pub fn select_pet_session(&self, session_id: &str) -> Result<Vec<PetMessage>, DbError> {
        let mut conn = self.conn.lock().map_err(|_| DbError::Lock)?;
        diesel::replace_into(system_settings::table)
            .values((
                system_settings::key.eq("pet_active_session_id"),
                system_settings::value.eq(session_id),
            ))
            .execute(&mut *conn)?;

        let messages = pet_messages::table
            .filter(pet_messages::session_id.eq(session_id))
            .order(pet_messages::id.asc())
            .select(PetMessage::as_select())
            .load::<PetMessage>(&mut *conn)?;
        Ok(messages)
    }

    pub fn delete_pet_session(&self, session_id: &str) -> Result<bool, DbError> {
        let mut conn = self.conn.lock().map_err(|_| DbError::Lock)?;
        diesel::delete(pet_messages::table.filter(pet_messages::session_id.eq(session_id)))
            .execute(&mut *conn)?;
        let deleted = diesel::delete(pet_sessions::table.find(session_id)).execute(&mut *conn)?;
        if let Some(active) = system_settings::table
            .find("pet_active_session_id")
            .select(system_settings::value)
            .first::<String>(&mut *conn)
            .optional()?
        {
            if active == session_id {
                diesel::delete(system_settings::table.find("pet_active_session_id"))
                    .execute(&mut *conn)?;
            }
        }
        Ok(deleted > 0)
    }

    pub fn rename_pet_session(&self, session_id: &str, title: &str) -> Result<bool, DbError> {
        let trimmed: String = title.trim().chars().take(64).collect();
        if trimmed.is_empty() {
            return Ok(false);
        }
        let mut conn = self.conn.lock().map_err(|_| DbError::Lock)?;
        let now = Utc::now().to_rfc3339();
        let updated = diesel::update(pet_sessions::table.find(session_id))
            .set((
                pet_sessions::title.eq(&trimmed),
                pet_sessions::updated_at.eq(&now),
            ))
            .execute(&mut *conn)?;
        Ok(updated > 0)
    }

    pub fn get_cache_settings(&self) -> Result<CacheSettings, DbError> {
        let max_sessions = self
            .get_setting("cache_max_sessions")?
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(50)
            .clamp(5, 5000);
        let max_logs = self
            .get_setting("cache_max_logs")?
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(200)
            .clamp(10, 5000);
        Ok(CacheSettings {
            max_sessions,
            max_logs,
        })
    }

    pub fn set_cache_settings(
        &self,
        max_sessions: i64,
        max_logs: i64,
    ) -> Result<CacheSettings, DbError> {
        let clamped_sessions = max_sessions.clamp(5, 5000);
        let clamped_logs = max_logs.clamp(10, 5000);
        self.set_setting("cache_max_sessions", &clamped_sessions.to_string())?;
        self.set_setting("cache_max_logs", &clamped_logs.to_string())?;

        let mut conn = self.conn.lock().map_err(|_| DbError::Lock)?;
        Self::prune_sessions_locked(&mut conn, clamped_sessions)?;
        Self::prune_logs_locked(&mut conn, clamped_logs)?;
        Ok(CacheSettings {
            max_sessions: clamped_sessions,
            max_logs: clamped_logs,
        })
    }

    pub fn get_cache_stats(&self) -> Result<CacheStats, DbError> {
        let mut conn = self.conn.lock().map_err(|_| DbError::Lock)?;
        let api_sessions_count: i64 = sessions::table.count().get_result(&mut *conn)?;
        let pet_sessions_count: i64 = pet_sessions::table.count().get_result(&mut *conn)?;
        let logs_count: i64 = gateway_logs::table.count().get_result(&mut *conn)?;
        Ok(CacheStats {
            api_sessions_count,
            pet_sessions_count,
            logs_count,
        })
    }

    pub fn insert_gateway_log(&self, entry: &GatewayLogEntry) -> Result<(), DbError> {
        let max_logs = self
            .get_setting("cache_max_logs")?
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(200)
            .clamp(10, 5000);
        let mut conn = self.conn.lock().map_err(|_| DbError::Lock)?;
        diesel::insert_into(gateway_logs::table)
            .values(&NewGatewayLogRow {
                id: &entry.id,
                timestamp: &entry.timestamp,
                endpoint: &entry.endpoint,
                model: &entry.model,
                status_code: entry.status_code as i32,
                latency_ms: entry.latency_ms as i64,
                stream: if entry.stream { 1 } else { 0 },
                error: entry.error.as_deref(),
            })
            .execute(&mut *conn)?;
        Self::prune_logs_locked(&mut conn, max_logs)?;
        Ok(())
    }

    pub fn list_gateway_logs(&self, limit: i64) -> Result<Vec<GatewayLogEntry>, DbError> {
        let mut conn = self.conn.lock().map_err(|_| DbError::Lock)?;
        let rows = gateway_logs::table
            .order(gateway_logs::timestamp.desc())
            .limit(limit.clamp(1, 5000))
            .select(GatewayLogRow::as_select())
            .load::<GatewayLogRow>(&mut *conn)?;
        Ok(rows
            .into_iter()
            .map(|r| GatewayLogEntry {
                id: r.id,
                timestamp: r.timestamp,
                endpoint: r.endpoint,
                model: r.model,
                status_code: r.status_code as u16,
                latency_ms: r.latency_ms.max(0) as u64,
                stream: r.stream != 0,
                error: r.error,
            })
            .collect())
    }

    pub fn clear_gateway_logs(&self) -> Result<(), DbError> {
        let mut conn = self.conn.lock().map_err(|_| DbError::Lock)?;
        diesel::delete(gateway_logs::table).execute(&mut *conn)?;
        Ok(())
    }

    pub fn prune_old_sessions(&self) -> Result<(), DbError> {
        let max_sessions = self
            .get_setting("cache_max_sessions")?
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(50)
            .clamp(5, 5000);
        let mut conn = self.conn.lock().map_err(|_| DbError::Lock)?;
        Self::prune_sessions_locked(&mut conn, max_sessions)
    }

    fn prune_logs_locked(conn: &mut SqliteConnection, max_logs: i64) -> Result<(), DbError> {
        let excess_ids: Vec<String> = gateway_logs::table
            .order(gateway_logs::timestamp.desc())
            .offset(max_logs)
            .select(gateway_logs::id)
            .load::<String>(conn)?;
        if !excess_ids.is_empty() {
            diesel::delete(gateway_logs::table.filter(gateway_logs::id.eq_any(&excess_ids)))
                .execute(conn)?;
        }
        Ok(())
    }

    fn prune_sessions_locked(
        conn: &mut SqliteConnection,
        max_sessions: i64,
    ) -> Result<(), DbError> {
        diesel::sql_query(
            "DELETE FROM sessions WHERE rowid IN (
                SELECT rowid FROM sessions ORDER BY last_used DESC LIMIT -1 OFFSET ?
            )",
        )
        .bind::<diesel::sql_types::BigInt, _>(max_sessions)
        .execute(conn)?;

        let excess_pet_sids: Vec<String> = pet_sessions::table
            .order(pet_sessions::updated_at.desc())
            .offset(max_sessions)
            .select(pet_sessions::session_id)
            .load::<String>(conn)?;
        if !excess_pet_sids.is_empty() {
            diesel::delete(
                pet_sessions::table.filter(pet_sessions::session_id.eq_any(&excess_pet_sids)),
            )
            .execute(conn)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Queryable, Selectable)]
#[diesel(table_name = pet_sessions, check_for_backend(diesel::sqlite::Sqlite))]
pub struct PetSession {
    pub session_id: String,
    pub title: String,
    pub model: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Insertable)]
#[diesel(table_name = pet_sessions, check_for_backend(diesel::sqlite::Sqlite))]
struct NewPetSessionRow<'a> {
    session_id: &'a str,
    title: &'a str,
    model: &'a str,
    created_at: &'a str,
    updated_at: &'a str,
}

#[derive(Debug, Clone, Serialize, Deserialize, Queryable, Selectable)]
#[diesel(table_name = pet_messages, check_for_backend(diesel::sqlite::Sqlite))]
pub struct PetMessage {
    pub id: i32,
    pub session_id: String,
    pub role: String,
    pub content: String,
    pub created_at: String,
}

#[derive(Debug, Insertable)]
#[diesel(table_name = pet_messages, check_for_backend(diesel::sqlite::Sqlite))]
struct NewPetMessageRow<'a> {
    session_id: &'a str,
    role: &'a str,
    content: &'a str,
    created_at: &'a str,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PetState {
    pub selected_pet_id: String,
    pub pet_api_key: String,
    pub docked: bool,
    pub active_session_id: Option<String>,
    pub sessions: Vec<PetSession>,
    pub messages: Vec<PetMessage>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GatewayLogEntry {
    pub id: String,
    pub timestamp: String,
    pub endpoint: String,
    pub model: String,
    pub status_code: u16,
    pub latency_ms: u64,
    pub stream: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Queryable, Selectable)]
#[diesel(table_name = gateway_logs, check_for_backend(diesel::sqlite::Sqlite))]
struct GatewayLogRow {
    id: String,
    timestamp: String,
    endpoint: String,
    model: String,
    status_code: i32,
    latency_ms: i64,
    stream: i32,
    error: Option<String>,
}

#[derive(Debug, Insertable)]
#[diesel(table_name = gateway_logs, check_for_backend(diesel::sqlite::Sqlite))]
struct NewGatewayLogRow<'a> {
    id: &'a str,
    timestamp: &'a str,
    endpoint: &'a str,
    model: &'a str,
    status_code: i32,
    latency_ms: i64,
    stream: i32,
    error: Option<&'a str>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CacheSettings {
    pub max_sessions: i64,
    pub max_logs: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CacheStats {
    pub api_sessions_count: i64,
    pub pet_sessions_count: i64,
    pub logs_count: i64,
}

#[cfg(test)]
mod session_migration_tests {
    use super::*;

    #[test]
    fn legacy_session_migration_keeps_owned_history_and_quarantines_unowned_rows() {
        let tmp = std::env::temp_dir().join(format!(
            "web2ai_session_migrate_{}.db",
            uuid::Uuid::new_v4()
        ));
        {
            let mut conn = SqliteConnection::establish(tmp.to_str().unwrap()).unwrap();
            conn.batch_execute(
                "CREATE TABLE sessions (
                    session_id TEXT PRIMARY KEY, data TEXT NOT NULL,
                    last_used REAL NOT NULL, api_key_hash TEXT, created_at REAL NOT NULL
                );
                CREATE TABLE assistant_cache (
                    hash_key TEXT PRIMARY KEY, session_id TEXT NOT NULL, last_used REAL NOT NULL,
                    FOREIGN KEY(session_id) REFERENCES sessions(session_id) ON DELETE CASCADE
                );
                INSERT INTO sessions VALUES
                    ('common', '{\"history\":[\"owner-a-history\"]}', 1, 'owner-a', 1),
                    ('ownerless', '{\"history\":[\"old-history\"]}', 1, NULL, 1);
                INSERT INTO assistant_cache VALUES ('assistant-hash', 'common', 1);",
            )
            .unwrap();
        }
        let db = Database::open(&tmp).unwrap();
        assert_eq!(
            db.lookup_assistant_hash("assistant-hash", "owner-a")
                .unwrap()
                .as_deref(),
            Some("common")
        );
        assert!(db
            .get_session_data("ownerless", Some("owner-a"))
            .unwrap()
            .is_none());
        assert!(db.get_session_data("ownerless", None).unwrap().is_some());
        let reply = serde_json::json!({"history": ["owner-b-history"]});
        db.save_session_data("common", reply.as_object().unwrap(), Some("owner-b"))
            .unwrap();
        drop(db);
        let reopened = Database::open(&tmp).unwrap();
        assert_eq!(
            reopened
                .get_session_data("common", Some("owner-a"))
                .unwrap()
                .unwrap()["history"][0],
            "owner-a-history"
        );
        assert_eq!(
            reopened
                .get_session_data("common", Some("owner-b"))
                .unwrap()
                .unwrap()["history"][0],
            "owner-b-history"
        );
        let _ = std::fs::remove_file(tmp);
    }
}
