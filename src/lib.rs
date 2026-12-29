use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path as StdPath, PathBuf};
use std::sync::Arc;
use std::time::Duration as StdDuration;

use axum::{
    Json, Router,
    extract::{Multipart, Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD as BASE64_STANDARD, URL_SAFE_NO_PAD};
use chrono::{DateTime, Duration, Utc};
use dashmap::DashMap;
use hmac::{Hmac, Mac};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Sha256;
use sqlx::{PgPool, Row};
use tower::Layer;
use tower_http::cors::CorsLayer;
use tower_http::normalize_path::{NormalizePath, NormalizePathLayer};
use uuid::Uuid;

pub const GATEWAY_SERVICE_NAME: &str = "gateway";
pub const GATEWAY_DEFAULT_PORT: u16 = 8790;

const PLUGIN_ID: &str = "feishu";
const DOMAIN_FEISHU: &str = "feishu";
const DOMAIN_LARK: &str = "lark";
const DEFAULT_OAUTH_SCOPES: &str = "contact:user.base:readonly offline_access";
const CALLBACK_MODE_LONG_CONNECTION: &str = "long_connection";
const PROJECT_SCOPE_PREFIX: &str = "project:";
const BIND_STATE_TTL_SECONDS: i64 = 600;
const CHATS_CACHE_TTL_SECONDS: i64 = 60;
const USERS_CACHE_TTL_SECONDS: i64 = 120;

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ApprovalCardRequest {
    pub title: String,
    pub subtitle: String,
    pub markdown_body: String,
    pub callback_token: String,
    pub template_color: String,
}

#[derive(Debug, Clone)]
struct FeishuEndpoints {
    ws_domain: &'static str,
    open_base_url: &'static str,
    authorize_url: &'static str,
    qr_authorize_url: &'static str,
    token_url: &'static str,
    user_info_url: &'static str,
    applink_host: &'static str,
}

#[derive(Debug, Clone)]
struct FeishuCredentials {
    domain: String,
    app_id: String,
    app_secret: String,
    redirect_uri: String,
    oauth_scopes: String,
    login_enabled: bool,
    callback_mode: String,
    auto_match_email: bool,
    source: String,
    identity_scope: String,
    endpoints: FeishuEndpoints,
}

#[derive(Debug, Clone)]
struct FeishuProjectConfig {
    override_credentials: bool,
    domain: String,
    app_id: String,
    app_secret: String,
    redirect_uri: String,
    oauth_scopes: String,
    callback_mode: String,
    default_notify_enabled: bool,
    default_notify_open_ids: Vec<String>,
    default_notify_chat_ids: Vec<String>,
    default_urgent_mode: String,
    thread_aggregation_enabled: bool,
    webhook_enabled: bool,
    webhook_url: String,
    webhook_secret: String,
}

#[derive(Debug, Clone)]
struct PendingBindState {
    user_id: i64,
    project_id: Option<i64>,
    expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
struct IdentityRow {
    scope: String,
    external_id: String,
    union_id: String,
    display_name: String,
    avatar_url: String,
    extra: Value,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
struct ManagedServiceInfo {
    available: bool,
    service_name: String,
    status: String,
    runtime_driver: String,
    external_override_enabled: bool,
    endpoint_url: String,
    token: String,
}

impl ManagedServiceInfo {
    fn unavailable() -> Self {
        Self {
            available: false,
            service_name: GATEWAY_SERVICE_NAME.to_string(),
            status: "UNAVAILABLE".to_string(),
            runtime_driver: String::new(),
            external_override_enabled: false,
            endpoint_url: String::new(),
            token: String::new(),
        }
    }

    fn to_meta_json(&self) -> Value {
        json!({
            "available": self.available,
            "service_name": self.service_name,
            "status": self.status,
            "runtime_driver": self.runtime_driver,
            "external_override_enabled": self.external_override_enabled,
            "endpoint_url": self.endpoint_url
        })
    }
}

#[derive(Debug, Serialize)]
struct SimpleJwtClaims {
    token_type: String,
    exp: usize,
    iat: usize,
    jti: String,
    user_id: i64,
}

pub fn build_approval_card_v2(request: &ApprovalCardRequest) -> Result<Value, String> {
    if request.title.trim().is_empty() {
        return Err("飞书卡片标题不能为空".to_string());
    }
    if request.callback_token.trim().is_empty() {
        return Err("审批回调令牌不能为空".to_string());
    }
    let template = match request.template_color.as_str() {
        "blue" | "green" | "orange" | "red" | "turquoise" | "indigo" => {
            request.template_color.as_str()
        }
        _ => return Err("不支持的飞书卡片标题色值".to_string()),
    };
    Ok(json!({
        "schema": "2.0",
        "config": {
            "wide_screen_mode": true,
            "update_multi": true
        },
        "header": {
            "template": template,
            "title": { "tag": "plain_text", "content": request.title },
            "subtitle": { "tag": "plain_text", "content": request.subtitle }
        },
        "body": {
            "elements": [
                { "tag": "markdown", "content": request.markdown_body },
                {
                    "tag": "column_set",
                    "flex_mode": "none",
                    "columns": [
                        {
                            "tag": "column",
                            "width": "auto",
                            "elements": [
                                {
                                    "tag": "button",
                                    "type": "primary",
                                    "text": { "tag": "plain_text", "content": "同意" },
                                    "value": { "decision": "approve", "callback_token": request.callback_token }
                                }
                            ]
                        },
                        {
                            "tag": "column",
                            "width": "auto",
                            "elements": [
                                {
                                    "tag": "button",
                                    "type": "danger",
                                    "text": { "tag": "plain_text", "content": "拒绝" },
                                    "value": { "decision": "reject", "callback_token": request.callback_token }
                                }
                            ]
                        }
                    ]
                }
            ]
        }
    }))
}

pub fn api_base_for_domain(domain: &str) -> &'static str {
    if domain.eq_ignore_ascii_case(DOMAIN_LARK) {
        "https://open.larksuite.com"
    } else {
        "https://open.feishu.cn"
    }
}

fn resolve_endpoints(domain: &str) -> FeishuEndpoints {
    if domain.trim().eq_ignore_ascii_case(DOMAIN_LARK) {
        FeishuEndpoints {
            ws_domain: "https://open.larksuite.com",
            open_base_url: "https://open.larksuite.com/open-apis",
            authorize_url: "https://accounts.larksuite.com/open-apis/authen/v1/authorize",
            qr_authorize_url: "https://passport.larksuite.com/suite/passport/oauth/authorize",
            token_url: "https://open.larksuite.com/open-apis/authen/v2/oauth/token",
            user_info_url: "https://open.larksuite.com/open-apis/authen/v1/user_info",
            applink_host: "applink.larksuite.com",
        }
    } else {
        FeishuEndpoints {
            ws_domain: "https://open.feishu.cn",
            open_base_url: "https://open.feishu.cn/open-apis",
            authorize_url: "https://accounts.feishu.cn/open-apis/authen/v1/authorize",
            qr_authorize_url: "https://passport.feishu.cn/suite/passport/oauth/authorize",
            token_url: "https://open.feishu.cn/open-apis/authen/v2/oauth/token",
            user_info_url: "https://open.feishu.cn/open-apis/authen/v1/user_info",
            applink_host: "applink.feishu.cn",
        }
    }
}

fn normalize_domain(raw: Option<&str>) -> String {
    if raw
        .unwrap_or(DOMAIN_FEISHU)
        .trim()
        .eq_ignore_ascii_case(DOMAIN_LARK)
    {
        DOMAIN_LARK.to_string()
    } else {
        DOMAIN_FEISHU.to_string()
    }
}

fn build_chat_applink(chat_id: &str, domain: &str) -> String {
    let trimmed = chat_id.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let host = resolve_endpoints(domain).applink_host;
    format!("https://{host}/client/chat/open?openChatId={trimmed}")
}

fn form_encode_component(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    for byte in input.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                output.push(*byte as char);
            }
            b' ' => output.push('+'),
            _ => output.push_str(&format!("%{:02X}", byte)),
        }
    }
    output
}

fn parse_bool_flag(raw: Option<&str>) -> bool {
    matches!(
        raw.unwrap_or("").trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes"
    )
}

fn project_identity_scope(project_id: i64) -> String {
    format!("{PROJECT_SCOPE_PREFIX}{project_id}")
}

fn parse_project_id_from_scope(scope: &str) -> Option<i64> {
    scope
        .trim()
        .strip_prefix(PROJECT_SCOPE_PREFIX)
        .and_then(|value| value.parse::<i64>().ok())
}

fn parse_optional_i64(value: Option<&Value>) -> Option<i64> {
    let item = value?;
    match item {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn build_user_avatar_url(user_id: i64, avatar_file: &str) -> String {
    let trimmed = avatar_file.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let stem = StdPath::new(trimmed)
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("");
    let version = stem.rsplit('_').next().unwrap_or(stem);
    if version.is_empty() {
        return String::new();
    }
    format!("/api/auth/users/{user_id}/avatar/?v={version}")
}

fn extract_avatar_url_from_value(value: Option<&Value>) -> String {
    let Some(item) = value else {
        return String::new();
    };
    if let Some(text) = item.as_str() {
        return text.trim().to_string();
    }
    if let Some(object) = item.as_object() {
        for key in [
            "avatar_640",
            "avatar_240",
            "avatar_origin",
            "avatar_72",
            "avatar_big",
            "avatar_middle",
            "avatar_url",
            "avatar_thumb",
        ] {
            if let Some(text) = object.get(key).and_then(Value::as_str) {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    return trimmed.to_string();
                }
            }
        }
    }
    String::new()
}

fn extract_oauth_avatar_url(user_info: &Value) -> String {
    for key in ["avatar_big", "avatar_middle", "avatar_url", "avatar_thumb"] {
        if let Some(text) = user_info.get(key).and_then(Value::as_str) {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    extract_avatar_url_from_value(user_info.get("avatar"))
}

pub struct LarkPluginState {
    pub pool: Option<PgPool>,
    pub host_url: String,
    pub jwt_secret: String,
    pub data_dir: Option<PathBuf>,
    pub bindings: DashMap<String, Value>,
    pub approvals: DashMap<String, Value>,
    pub gateway_token: String,
    bind_states: DashMap<String, PendingBindState>,
    tenant_tokens: DashMap<String, (DateTime<Utc>, String)>,
    chats_cache: DashMap<String, (DateTime<Utc>, Vec<Value>)>,
    users_cache: DashMap<String, (DateTime<Utc>, Vec<Value>)>,
    pub http_client: reqwest::Client,
}

impl Default for LarkPluginState {
    fn default() -> Self {
        Self::new(None, String::new())
    }
}

impl LarkPluginState {
    pub fn new(data_dir: Option<PathBuf>, gateway_token: String) -> Self {
        let host_url = std::env::var("TASKNEXUS_HOST_URL")
            .unwrap_or_else(|_| "http://127.0.0.1:8080".to_string());
        let jwt_secret = std::env::var("JWT_SECRET")
            .or_else(|_| std::env::var("JWT_SECRET_KEY"))
            .unwrap_or_default();
        Self::with_pg(None, host_url, jwt_secret, data_dir, gateway_token)
    }

    pub fn with_pg(
        pool: Option<PgPool>,
        host_url: String,
        jwt_secret: String,
        data_dir: Option<PathBuf>,
        gateway_token: String,
    ) -> Self {
        Self {
            pool,
            host_url: host_url.trim_end_matches('/').to_string(),
            jwt_secret,
            data_dir,
            bindings: DashMap::new(),
            approvals: DashMap::new(),
            gateway_token,
            bind_states: DashMap::new(),
            tenant_tokens: DashMap::new(),
            chats_cache: DashMap::new(),
            users_cache: DashMap::new(),
            http_client: reqwest::Client::builder()
                .timeout(StdDuration::from_secs(10))
                .build()
                .unwrap_or_default(),
        }
    }
}

fn parse_global_credentials(config: &Value, secrets: &Value) -> FeishuCredentials {
    let domain = normalize_domain(config.get("domain").and_then(Value::as_str));
    let endpoints = resolve_endpoints(&domain);
    let app_id = config
        .get("app_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let app_secret = secrets
        .get("app_secret")
        .or_else(|| secrets.get("app_secret_encrypted"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let redirect_uri = config
        .get("redirect_uri")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let oauth_scopes = match config.get("oauth_scopes").and_then(Value::as_str) {
        Some(value) => value.split_whitespace().collect::<Vec<&str>>().join(" "),
        None => DEFAULT_OAUTH_SCOPES.to_string(),
    };
    let login_enabled = config
        .get("login_enabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let callback_mode = config
        .get("callback_mode")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(CALLBACK_MODE_LONG_CONNECTION)
        .to_ascii_lowercase();
    let auto_match_email = config
        .get("auto_match_email")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    FeishuCredentials {
        domain,
        app_id,
        app_secret,
        redirect_uri,
        oauth_scopes,
        login_enabled,
        callback_mode,
        auto_match_email,
        source: "global".to_string(),
        identity_scope: String::new(),
        endpoints,
    }
}

fn parse_string_list(value: Option<&Value>) -> Vec<String> {
    let Some(items) = value.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut output = Vec::new();
    let mut seen = HashSet::new();
    for item in items {
        let cleaned = item.as_str().unwrap_or("").trim();
        if !cleaned.is_empty() && seen.insert(cleaned.to_string()) {
            output.push(cleaned.to_string());
        }
    }
    output
}

fn parse_project_config(config: &Value, secrets: &Value) -> FeishuProjectConfig {
    let domain = normalize_domain(config.get("domain").and_then(Value::as_str));
    let oauth_scopes = match config.get("oauth_scopes").and_then(Value::as_str) {
        Some(value) => value.split_whitespace().collect::<Vec<&str>>().join(" "),
        None => DEFAULT_OAUTH_SCOPES.to_string(),
    };
    FeishuProjectConfig {
        override_credentials: config
            .get("override_credentials")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        domain,
        app_id: config
            .get("app_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
        app_secret: secrets
            .get("app_secret")
            .or_else(|| secrets.get("app_secret_encrypted"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
        redirect_uri: config
            .get("redirect_uri")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
        oauth_scopes,
        callback_mode: config
            .get("callback_mode")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(CALLBACK_MODE_LONG_CONNECTION)
            .to_ascii_lowercase(),
        default_notify_enabled: config
            .get("default_notify_enabled")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        default_notify_open_ids: parse_string_list(config.get("default_notify_open_ids")),
        default_notify_chat_ids: parse_string_list(config.get("default_notify_chat_ids")),
        default_urgent_mode: config
            .get("default_urgent_mode")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("none")
            .to_ascii_lowercase(),
        thread_aggregation_enabled: config
            .get("thread_aggregation_enabled")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        webhook_enabled: config
            .get("webhook_enabled")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        webhook_url: config
            .get("webhook_url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
        webhook_secret: secrets
            .get("webhook_secret")
            .or_else(|| secrets.get("webhook_secret_encrypted"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
    }
}

async fn decrypt_via_host(state: &LarkPluginState, ciphertext: &str) -> String {
    let trimmed = ciphertext.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let url = format!("{}/_internal/host/crypto/decrypt", state.host_url);
    if let Ok(response) = state
        .http_client
        .post(&url)
        .json(&json!({ "ciphertext": trimmed }))
        .send()
        .await
    {
        if response.status().is_success() {
            if let Ok(parsed) = response.json::<Value>().await {
                if let Some(plain) = parsed.get("plaintext").and_then(Value::as_str) {
                    return plain.trim().to_string();
                }
            }
        }
    }
    trimmed.to_string()
}

async fn encrypt_via_host(state: &LarkPluginState, plaintext: &str) -> String {
    let trimmed = plaintext.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let url = format!("{}/_internal/host/crypto/encrypt", state.host_url);
    if let Ok(response) = state
        .http_client
        .post(&url)
        .json(&json!({ "plaintext": trimmed }))
        .send()
        .await
    {
        if response.status().is_success() {
            if let Ok(parsed) = response.json::<Value>().await {
                if let Some(cipher) = parsed.get("ciphertext").and_then(Value::as_str) {
                    return cipher.trim().to_string();
                }
            }
        }
    }
    trimmed.to_string()
}

async fn load_global_credentials(state: &LarkPluginState) -> FeishuCredentials {
    let host_config_url = format!("{}/_internal/host/plugins/{PLUGIN_ID}/config", state.host_url);
    if let Ok(response) = state.http_client.get(&host_config_url).send().await {
        if response.status().is_success() {
            if let Ok(parsed) = response.json::<Value>().await {
                let config = parsed.get("config").cloned().unwrap_or_else(|| json!({}));
                let secrets = parsed.get("secrets").cloned().unwrap_or_else(|| json!({}));
                let has_data = config.as_object().is_some_and(|map| !map.is_empty())
                    || secrets.as_object().is_some_and(|map| !map.is_empty());
                if has_data {
                    return parse_global_credentials(&config, &secrets);
                }
            }
        }
    }

    if let Some(pool) = &state.pool {
        if let Ok(Some(record)) = sqlx::query(
            "SELECT config, secrets FROM public.plugin_system_pluginglobalconfig WHERE plugin_id = $1 LIMIT 1",
        )
        .bind(PLUGIN_ID)
        .fetch_optional(pool)
        .await
        {
            let config: Value = record.try_get("config").unwrap_or_else(|_| json!({}));
            let mut secrets: Value = record.try_get("secrets").unwrap_or_else(|_| json!({}));
            if let Some(encrypted) = secrets
                .get("app_secret_encrypted")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
            {
                let plain = decrypt_via_host(state, &encrypted).await;
                if let Some(object) = secrets.as_object_mut() {
                    object.insert("app_secret".to_string(), Value::String(plain));
                }
            }
            return parse_global_credentials(&config, &secrets);
        }
    }

    parse_global_credentials(&json!({}), &json!({}))
}

async fn load_project_config(state: &LarkPluginState, project_id: i64) -> FeishuProjectConfig {
    let host_config_url = format!(
        "{}/_internal/host/projects/{project_id}/plugins/{PLUGIN_ID}/config",
        state.host_url
    );
    if let Ok(response) = state.http_client.get(&host_config_url).send().await {
        if response.status().is_success() {
            if let Ok(parsed) = response.json::<Value>().await {
                let config = parsed.get("config").cloned().unwrap_or_else(|| json!({}));
                let secrets = parsed.get("secrets").cloned().unwrap_or_else(|| json!({}));
                let has_data = config.as_object().is_some_and(|map| !map.is_empty())
                    || secrets.as_object().is_some_and(|map| !map.is_empty());
                if has_data {
                    return parse_project_config(&config, &secrets);
                }
            }
        }
    }

    if let Some(pool) = &state.pool {
        if let Ok(Some(record)) = sqlx::query(
            "SELECT config, secrets FROM public.projects_projectpluginconfig
             WHERE project_id = $1 AND plugin_id = $2 LIMIT 1",
        )
        .bind(project_id)
        .bind(PLUGIN_ID)
        .fetch_optional(pool)
        .await
        {
            let config: Value = record.try_get("config").unwrap_or_else(|_| json!({}));
            let mut secrets: Value = record.try_get("secrets").unwrap_or_else(|_| json!({}));
            for (encrypted_key, plain_key) in [
                ("app_secret_encrypted", "app_secret"),
                ("webhook_secret_encrypted", "webhook_secret"),
            ] {
                if let Some(encrypted) = secrets
                    .get(encrypted_key)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string)
                {
                    let plain = decrypt_via_host(state, &encrypted).await;
                    if let Some(object) = secrets.as_object_mut() {
                        object.insert(plain_key.to_string(), Value::String(plain));
                    }
                }
            }
            return parse_project_config(&config, &secrets);
        }
    }

    parse_project_config(&json!({}), &json!({}))
}

async fn resolve_effective_credentials(
    state: &LarkPluginState,
    project_id: Option<i64>,
) -> FeishuCredentials {
    let global = load_global_credentials(state).await;
    let Some(project_id) = project_id else {
        return global;
    };
    let project_config = load_project_config(state, project_id).await;
    if !project_config.override_credentials {
        return global;
    }
    let uses_distinct_app =
        !project_config.app_id.is_empty() && project_config.app_id != global.app_id;
    let redirect_uri = if !project_config.redirect_uri.is_empty() {
        project_config.redirect_uri
    } else {
        global.redirect_uri
    };
    let endpoints = resolve_endpoints(&project_config.domain);
    FeishuCredentials {
        domain: project_config.domain,
        app_id: project_config.app_id,
        app_secret: project_config.app_secret,
        redirect_uri,
        oauth_scopes: project_config.oauth_scopes,
        login_enabled: global.login_enabled,
        callback_mode: project_config.callback_mode,
        auto_match_email: global.auto_match_email,
        source: "project".to_string(),
        identity_scope: if uses_distinct_app {
            project_identity_scope(project_id)
        } else {
            String::new()
        },
        endpoints,
    }
}

async fn load_gateway_service(state: &LarkPluginState) -> ManagedServiceInfo {
    if let Some(pool) = &state.pool {
        if let Ok(Some(record)) = sqlx::query(
            "SELECT service_name, status, runtime_driver, external_override_enabled,
                    endpoint_url, external_override_url, encrypted_token,
                    external_override_encrypted_token
             FROM public.plugin_system_pluginmanagedservice
             WHERE plugin_id = $1 AND service_name = $2
             LIMIT 1",
        )
        .bind(PLUGIN_ID)
        .bind(GATEWAY_SERVICE_NAME)
        .fetch_optional(pool)
        .await
        {
            let external_override_enabled: bool = record
                .try_get("external_override_enabled")
                .unwrap_or(false);
            let raw_endpoint: String = if external_override_enabled {
                record.try_get("external_override_url").unwrap_or_default()
            } else {
                record.try_get("endpoint_url").unwrap_or_default()
            };
            let endpoint_url = raw_endpoint.trim().trim_end_matches('/').to_string();
            let raw_token: String = if external_override_enabled {
                record
                    .try_get("external_override_encrypted_token")
                    .unwrap_or_default()
            } else {
                record.try_get("encrypted_token").unwrap_or_default()
            };
            let token = decrypt_via_host(state, &raw_token).await;
            return ManagedServiceInfo {
                available: !endpoint_url.is_empty(),
                service_name: record
                    .try_get::<String, _>("service_name")
                    .unwrap_or_else(|_| GATEWAY_SERVICE_NAME.to_string()),
                status: record
                    .try_get::<String, _>("status")
                    .unwrap_or_else(|_| "PENDING".to_string()),
                runtime_driver: record.try_get::<String, _>("runtime_driver").unwrap_or_default(),
                external_override_enabled,
                endpoint_url,
                token,
            };
        }
    }

    let managed_url = format!(
        "{}/_internal/host/managed-services/{PLUGIN_ID}/{GATEWAY_SERVICE_NAME}",
        state.host_url
    );
    if let Ok(response) = state.http_client.get(&managed_url).send().await {
        if response.status().is_success() {
            if let Ok(parsed) = response.json::<Value>().await {
                let endpoint_url = parsed
                    .get("endpoint_url")
                    .or_else(|| parsed.get("base_url"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .trim_end_matches('/')
                    .to_string();
                if !endpoint_url.is_empty() {
                    let raw_token = parsed
                        .get("auth_token")
                        .or_else(|| parsed.get("token"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let token = decrypt_via_host(state, raw_token).await;
                    return ManagedServiceInfo {
                        available: true,
                        service_name: GATEWAY_SERVICE_NAME.to_string(),
                        status: parsed
                            .get("status")
                            .and_then(Value::as_str)
                            .unwrap_or("READY")
                            .to_string(),
                        runtime_driver: parsed
                            .get("runtime_driver")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        external_override_enabled: parsed
                            .get("is_override")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                        endpoint_url,
                        token,
                    };
                }
            }
        }
    }

    ManagedServiceInfo::unavailable()
}

fn caller_user_id_opt(headers: &HeaderMap) -> Option<i64> {
    headers
        .get("x-tasknexus-user-id")
        .and_then(|value| value.to_str().ok())
        .and_then(|text| text.trim().parse::<i64>().ok())
}

fn caller_username(headers: &HeaderMap) -> String {
    headers
        .get("x-tasknexus-username")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("admin")
        .trim()
        .to_string()
}

fn caller_role(headers: &HeaderMap) -> String {
    headers
        .get("x-tasknexus-role")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .trim()
        .to_uppercase()
}

fn caller_user(headers: &HeaderMap) -> String {
    headers
        .get("x-tasknexus-user-id")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("anonymous")
        .to_string()
}

async fn is_owner_user(pool: &PgPool, user_id: i64, role_header: &str) -> bool {
    if role_header == "OWNER" || role_header == "SUPER_ADMIN" {
        return true;
    }
    sqlx::query_scalar::<_, bool>(
        "SELECT (platform_role = 'OWNER' OR is_superuser) FROM public.users_user WHERE id = $1 LIMIT 1",
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
    .unwrap_or(false)
}

async fn list_accessible_projects(
    pool: &PgPool,
    user_id: i64,
    role_header: &str,
) -> Vec<(i64, String)> {
    let rows = if is_owner_user(pool, user_id, role_header).await {
        sqlx::query("SELECT id::bigint AS id, name FROM public.projects_project ORDER BY name ASC, id ASC")
            .fetch_all(pool)
            .await
            .unwrap_or_default()
    } else {
        sqlx::query(
            "SELECT DISTINCT p.id::bigint AS id, p.name
             FROM public.projects_project p
             JOIN public.projects_projectmember m ON m.project_id = p.id
             WHERE m.user_id = $1
             ORDER BY p.name ASC, p.id ASC",
        )
        .bind(user_id)
        .fetch_all(pool)
        .await
        .unwrap_or_default()
    };
    rows.into_iter()
        .map(|row| {
            (
                row.try_get::<i64, _>("id").unwrap_or_default(),
                row.try_get::<String, _>("name").unwrap_or_default(),
            )
        })
        .collect()
}

async fn verify_project_access(
    pool: &PgPool,
    user_id: i64,
    role_header: &str,
    project_id: i64,
) -> Result<(i64, String), String> {
    let project_name: Option<String> = sqlx::query_scalar(
        "SELECT name FROM public.projects_project WHERE id = $1 LIMIT 1",
    )
    .bind(project_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| format!("查询项目失败：{error}"))?;
    let Some(name) = project_name else {
        return Err("目标项目不存在。".to_string());
    };
    if is_owner_user(pool, user_id, role_header).await {
        return Ok((project_id, name));
    }
    let is_member: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM public.projects_projectmember WHERE project_id = $1 AND user_id = $2)",
    )
    .bind(project_id)
    .bind(user_id)
    .fetch_one(pool)
    .await
    .unwrap_or(false);
    if !is_member {
        return Err("你无权访问该项目。".to_string());
    }
    Ok((project_id, name))
}

async fn load_user_identity(
    pool: &PgPool,
    user_id: i64,
    scope: &str,
) -> Option<IdentityRow> {
    let row = sqlx::query(
        "SELECT scope, external_id, union_id, display_name, avatar_url, extra, updated_at
         FROM public.users_externaluseridentity
         WHERE user_id = $1 AND provider = $2 AND scope = $3 AND external_id <> ''
         LIMIT 1",
    )
    .bind(user_id)
    .bind(PLUGIN_ID)
    .bind(scope)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()?;
    Some(IdentityRow {
        scope: row.try_get("scope").unwrap_or_default(),
        external_id: row.try_get("external_id").unwrap_or_default(),
        union_id: row.try_get("union_id").unwrap_or_default(),
        display_name: row.try_get("display_name").unwrap_or_default(),
        avatar_url: row.try_get("avatar_url").unwrap_or_default(),
        extra: row.try_get("extra").unwrap_or_else(|_| json!({})),
        updated_at: row
            .try_get::<DateTime<Utc>, _>("updated_at")
            .unwrap_or_else(|_| Utc::now()),
    })
}

fn serialize_feishu_binding(
    identity: Option<&IdentityRow>,
    project: Option<(i64, &str)>,
    configured: bool,
    domain: &str,
    app_id: &str,
) -> Value {
    let mut map = serde_json::Map::new();
    if let Some((project_id, project_name)) = project {
        map.insert("project_id".to_string(), json!(project_id));
        map.insert("project_name".to_string(), json!(project_name));
    }
    map.insert("configured".to_string(), json!(configured));
    if !domain.is_empty() {
        map.insert("domain".to_string(), json!(domain));
    }
    if !app_id.is_empty() {
        map.insert("app_id".to_string(), json!(app_id));
    }
    let Some(record) = identity else {
        map.insert("bound".to_string(), json!(false));
        return Value::Object(map);
    };
    let has_refresh = record
        .extra
        .get("refresh_token_encrypted")
        .and_then(Value::as_str)
        .is_some_and(|value| !value.is_empty());
    let expires_at = record
        .extra
        .get("expires_at")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(|value| json!(value))
        .unwrap_or(Value::Null);
    map.insert("bound".to_string(), json!(true));
    map.insert("open_id".to_string(), json!(record.external_id));
    map.insert("union_id".to_string(), json!(record.union_id));
    map.insert("feishu_name".to_string(), json!(record.display_name));
    map.insert("feishu_avatar_url".to_string(), json!(record.avatar_url));
    map.insert(
        "scope".to_string(),
        json!(record.extra.get("scope").and_then(Value::as_str).unwrap_or("")),
    );
    map.insert("expires_at".to_string(), expires_at);
    map.insert("has_refresh_token".to_string(), json!(has_refresh));
    map.insert("updated_at".to_string(), json!(record.updated_at.to_rfc3339()));
    Value::Object(map)
}

async fn get_tenant_access_token(
    state: &LarkPluginState,
    credentials: &FeishuCredentials,
    force_refresh: bool,
) -> Result<String, String> {
    if credentials.app_id.is_empty() || credentials.app_secret.is_empty() {
        return Err("飞书 App ID 或 App Secret 未配置，请在飞书插件配置页中完成配置。".to_string());
    }
    let cache_key = format!("{}:{}", credentials.domain, credentials.app_id);
    if !force_refresh {
        if let Some(entry) = state.tenant_tokens.get(&cache_key) {
            if entry.0 > Utc::now() {
                return Ok(entry.1.clone());
            }
        }
    }
    let url = format!(
        "{}/auth/v3/tenant_access_token/internal",
        credentials.endpoints.open_base_url
    );
    let response = state
        .http_client
        .post(&url)
        .json(&json!({
            "app_id": credentials.app_id,
            "app_secret": credentials.app_secret
        }))
        .send()
        .await
        .map_err(|error| format!("请求飞书认证接口异常：{error}"))?;
    let data: Value = response
        .json()
        .await
        .map_err(|error| format!("解析飞书认证响应失败：{error}"))?;
    if data.get("code").and_then(Value::as_i64) != Some(0) {
        let message = data
            .get("msg")
            .and_then(Value::as_str)
            .unwrap_or("未知错误");
        return Err(format!("获取飞书 Token 失败：{message}"));
    }
    let token = data
        .get("tenant_access_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    if token.is_empty() {
        return Err("飞书返回空的 tenant_access_token。".to_string());
    }
    let expire = data.get("expire").and_then(Value::as_i64).unwrap_or(5400);
    let ttl = (expire - 300).clamp(60, 5400);
    state
        .tenant_tokens
        .insert(cache_key, (Utc::now() + Duration::seconds(ttl), token.clone()));
    Ok(token)
}

async fn resolve_open_ids_by_emails(
    state: &LarkPluginState,
    credentials: &FeishuCredentials,
    emails: &[String],
) -> HashMap<String, String> {
    if !credentials.auto_match_email || emails.is_empty() {
        return HashMap::new();
    }
    let Ok(token) = get_tenant_access_token(state, credentials, false).await else {
        return HashMap::new();
    };
    let mut matched = HashMap::new();
    for chunk in emails.chunks(50) {
        let response = match state
            .http_client
            .post(format!(
                "{}/contact/v3/users/batch_get_id",
                credentials.endpoints.open_base_url
            ))
            .query(&[("user_id_type", "open_id")])
            .header("Authorization", format!("Bearer {token}"))
            .json(&json!({ "emails": chunk }))
            .send()
            .await
        {
            Ok(response) => response,
            Err(_) => break,
        };
        if !response.status().is_success() {
            break;
        }
        let Ok(data) = response.json::<Value>().await else {
            break;
        };
        if data.get("code").and_then(Value::as_i64) != Some(0) {
            break;
        }
        if let Some(items) = data.pointer("/data/user_list").and_then(Value::as_array) {
            for item in items {
                let email = item
                    .get("email")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase();
                let open_id = item
                    .get("user_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if !email.is_empty() && !open_id.is_empty() {
                    matched.insert(email, open_id);
                }
            }
        }
    }
    matched
}

fn issue_jwt_pair(user_id: i64, jwt_secret: &str) -> Result<(String, String), String> {
    let now = Utc::now();
    let key = EncodingKey::from_secret(jwt_secret.as_bytes());
    let access_claims = SimpleJwtClaims {
        token_type: "access".to_string(),
        iat: now.timestamp() as usize,
        exp: (now + Duration::hours(12)).timestamp() as usize,
        jti: Uuid::now_v7().simple().to_string(),
        user_id,
    };
    let refresh_claims = SimpleJwtClaims {
        token_type: "refresh".to_string(),
        iat: now.timestamp() as usize,
        exp: (now + Duration::days(7)).timestamp() as usize,
        jti: Uuid::now_v7().simple().to_string(),
        user_id,
    };
    let access = encode(&Header::new(Algorithm::HS256), &access_claims, &key)
        .map_err(|error| format!("签发访问令牌失败：{error}"))?;
    let refresh = encode(&Header::new(Algorithm::HS256), &refresh_claims, &key)
        .map_err(|error| format!("签发刷新令牌失败：{error}"))?;
    Ok((access, refresh))
}

async fn exchange_oauth_code(
    state: &LarkPluginState,
    credentials: &FeishuCredentials,
    code: &str,
) -> Result<Value, String> {
    if credentials.app_id.is_empty() || credentials.app_secret.is_empty() {
        return Err("飞书应用凭证未配置。".to_string());
    }
    let response = state
        .http_client
        .post(credentials.endpoints.token_url)
        .json(&json!({
            "grant_type": "authorization_code",
            "client_id": credentials.app_id,
            "client_secret": credentials.app_secret,
            "code": code,
            "redirect_uri": credentials.redirect_uri
        }))
        .send()
        .await
        .map_err(|error| format!("换取飞书访问令牌失败：{error}"))?;
    let data: Value = response
        .json()
        .await
        .map_err(|error| format!("解析飞书令牌响应失败：{error}"))?;
    if data.get("error").is_some()
        || data.get("code").and_then(Value::as_i64).unwrap_or(0) != 0
    {
        let message = data
            .get("error_description")
            .or_else(|| data.get("message"))
            .or_else(|| data.get("msg"))
            .and_then(Value::as_str)
            .unwrap_or("未知错误");
        return Err(format!("换取飞书访问令牌失败：{message}"));
    }
    if data.get("access_token").is_some() {
        Ok(data)
    } else {
        Ok(data.get("data").cloned().unwrap_or_else(|| json!({})))
    }
}

async fn fetch_oauth_user_info(
    state: &LarkPluginState,
    credentials: &FeishuCredentials,
    access_token: &str,
) -> Result<Value, String> {
    let response = state
        .http_client
        .get(credentials.endpoints.user_info_url)
        .header("Authorization", format!("Bearer {access_token}"))
        .send()
        .await
        .map_err(|error| format!("获取飞书用户信息失败：{error}"))?;
    let status = response.status();
    let data: Value = response
        .json()
        .await
        .map_err(|error| format!("解析飞书用户信息失败：{error}"))?;
    if status != StatusCode::OK || data.get("code").and_then(Value::as_i64) != Some(0) {
        let message = data
            .get("message")
            .or_else(|| data.get("msg"))
            .and_then(Value::as_str)
            .unwrap_or("未知错误");
        return Err(format!("获取飞书用户信息失败：{message}"));
    }
    Ok(data.get("data").cloned().unwrap_or_else(|| json!({})))
}

async fn build_token_extra(
    state: &LarkPluginState,
    token_data: &Value,
    existing_extra: Option<&Value>,
    credentials: &FeishuCredentials,
) -> Value {
    let mut map = existing_extra
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    map.insert("domain".to_string(), json!(credentials.domain));
    if !credentials.app_id.is_empty() {
        map.insert("app_id".to_string(), json!(credentials.app_id));
    }
    if let Some(access_token) = token_data
        .get("access_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let encrypted = encrypt_via_host(state, access_token).await;
        map.insert("access_token_encrypted".to_string(), json!(encrypted));
    }
    if let Some(refresh_token) = token_data
        .get("refresh_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let encrypted = encrypt_via_host(state, refresh_token).await;
        map.insert("refresh_token_encrypted".to_string(), json!(encrypted));
    }
    let token_type = token_data
        .get("token_type")
        .and_then(Value::as_str)
        .unwrap_or("Bearer");
    let scope = token_data
        .get("scope")
        .and_then(Value::as_str)
        .unwrap_or(&credentials.oauth_scopes);
    map.insert("token_type".to_string(), json!(token_type));
    map.insert("scope".to_string(), json!(scope));
    if let Some(seconds) = token_data
        .get("expires_in")
        .and_then(Value::as_i64)
        .filter(|value| *value > 0)
    {
        map.insert(
            "expires_at".to_string(),
            json!((Utc::now() + Duration::seconds(seconds)).to_rfc3339()),
        );
    }
    if let Some(seconds) = token_data
        .get("refresh_token_expires_in")
        .and_then(Value::as_i64)
        .filter(|value| *value > 0)
    {
        map.insert(
            "refresh_expires_at".to_string(),
            json!((Utc::now() + Duration::seconds(seconds)).to_rfc3339()),
        );
    }
    Value::Object(map)
}

pub fn build_router(state: Arc<LarkPluginState>) -> Router {
    Router::new()
        .route("/_internal/health", get(internal_health))
        .route(
            "/_internal/components/{component_code}/execute",
            post(internal_execute_component),
        )
        .route("/_internal/mcp/{tool_name}/call", post(internal_call_mcp))
        .route(
            "/_internal/services/{service_name}/call",
            post(internal_call_service),
        )
        .route("/api/auth/feishu/login_url", get(get_login_url))
        .route("/api/auth/feishu/qr_login_url", get(get_qr_login_url))
        .route("/api/auth/feishu/callback", get(oauth_callback))
        .route("/api/auth/feishu/bind", post(bind_account))
        .route("/api/auth/feishu/unbind", post(unbind_account))
        .route("/api/auth/feishu/status", get(get_bind_status))
        .route("/api/auth/feishu/accounts", get(list_accounts))
        .route("/api/auth/feishu/avatar", get(get_avatar))
        .route("/api/feishu/login-status", get(login_status))
        .route("/api/feishu/worker-status", get(worker_status))
        .route("/api/feishu/bound-users", get(list_bound_users))
        .route("/api/feishu/users", get(list_users))
        .route("/api/feishu/chats", get(list_chats))
        .route("/api/feishu/project-defaults", get(project_defaults))
        .route("/api/feishu/test-connection", post(test_connection))
        .route("/api/feishu/send-test-card", post(send_test_card))
        .route("/api/feishu/send-file", post(send_file))
        .route(
            "/api/feishu/approvals/definitions/{approval_code}",
            get(get_approval_definition),
        )
        .route("/api/feishu/approvals/instances", post(create_approval_instance))
        .route(
            "/api/feishu/approvals/instances/{instance_code}",
            get(get_approval_instance),
        )
        .route("/api/feishu/card-callback", post(handle_card_callback))
        .route(
            "/api/feishu/card-callback/{project_id}",
            post(handle_card_callback),
        )
        .route("/api/feishu/events", post(handle_event_callback))
        .route("/api/feishu/events/{project_id}", post(handle_event_callback))
        .route("/api/feishu/internal/ws-apps", get(internal_ws_apps))
        .route("/api/feishu/internal/ws-event", post(internal_ws_event))
        .layer(CorsLayer::permissive())
        .with_state(state)
}

pub fn build_service(state: Arc<LarkPluginState>) -> NormalizePath<Router> {
    NormalizePathLayer::trim_trailing_slash().layer(build_router(state))
}

async fn internal_health() -> Json<Value> {
    Json(json!({ "ok": true, "plugin_id": "feishu", "version": "2.2.1" }))
}

#[derive(Deserialize)]
struct LoginUrlQuery {
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    project_id: Option<String>,
}

async fn get_login_url(
    State(state): State<Arc<LarkPluginState>>,
    headers: HeaderMap,
    Query(query): Query<LoginUrlQuery>,
) -> Response {
    let mut oauth_state = query.state.unwrap_or_default();
    let mut resolved_project_id: Option<i64> = None;
    if let Some(raw_project_id) = query
        .project_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let Some(user_id) = caller_user_id_opt(&headers) else {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "detail": "绑定项目飞书账号需要先登录。" })),
            )
                .into_response();
        };
        let Ok(project_id) = raw_project_id.parse::<i64>() else {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "detail": "请指定有效的项目 ID。" })),
            )
                .into_response();
        };
        if let Some(pool) = &state.pool {
            let role = caller_role(&headers);
            if let Err(error) = verify_project_access(pool, user_id, &role, project_id).await {
                return (StatusCode::FORBIDDEN, Json(json!({ "detail": error }))).into_response();
            }
        }
        resolved_project_id = Some(project_id);
        if oauth_state.is_empty() {
            let mut random_bytes = [0u8; 24];
            rand::thread_rng().fill_bytes(&mut random_bytes);
            let token = URL_SAFE_NO_PAD.encode(random_bytes);
            oauth_state = format!("feishu_bind:{token}");
            state.bind_states.insert(
                oauth_state.clone(),
                PendingBindState {
                    user_id,
                    project_id: Some(project_id),
                    expires_at: Utc::now() + Duration::seconds(BIND_STATE_TTL_SECONDS),
                },
            );
        }
    }

    let credentials = resolve_effective_credentials(&state, resolved_project_id).await;
    if credentials.app_id.is_empty() || credentials.redirect_uri.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "detail": "飞书应用 App ID 或 Redirect URI 未配置。" })),
        )
            .into_response();
    }

    let mut authorize_url = format!(
        "{}?app_id={}&redirect_uri={}&scope={}",
        credentials.endpoints.authorize_url,
        form_encode_component(&credentials.app_id),
        form_encode_component(&credentials.redirect_uri),
        form_encode_component(&credentials.oauth_scopes),
    );
    if !oauth_state.is_empty() {
        authorize_url.push_str(&format!("&state={}", form_encode_component(&oauth_state)));
    }
    Json(json!({
        "authorize_url": authorize_url,
        "state": oauth_state
    }))
    .into_response()
}

#[derive(Deserialize)]
struct QrLoginUrlQuery {
    #[serde(default)]
    state: Option<String>,
}

async fn get_qr_login_url(
    State(state): State<Arc<LarkPluginState>>,
    Query(query): Query<QrLoginUrlQuery>,
) -> Response {
    let oauth_state = query.state.unwrap_or_default();
    let credentials = load_global_credentials(&state).await;
    if credentials.app_id.is_empty() || credentials.redirect_uri.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "detail": "飞书应用 App ID 或 Redirect URI 未配置。" })),
        )
            .into_response();
    }
    let goto_url = format!(
        "{}?client_id={}&redirect_uri={}&response_type=code&state={}",
        credentials.endpoints.qr_authorize_url,
        form_encode_component(&credentials.app_id),
        form_encode_component(&credentials.redirect_uri),
        form_encode_component(&oauth_state)
    );
    let redirect_url_with_code = format!("{goto_url}&tmp_code={{tmp_code}}");
    Json(json!({
        "goto_url": goto_url,
        "redirect_url_with_code": redirect_url_with_code
    }))
    .into_response()
}

#[derive(Deserialize)]
struct CallbackQuery {
    code: Option<String>,
}

async fn oauth_callback(
    State(state): State<Arc<LarkPluginState>>,
    Query(query): Query<CallbackQuery>,
) -> Response {
    let code = query.code.as_deref().unwrap_or("").trim();
    if code.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "detail": "缺少授权码 code。" })),
        )
            .into_response();
    }
    let Some(pool) = &state.pool else {
        return Json(json!({ "ok": true, "code": code })).into_response();
    };
    let credentials = load_global_credentials(&state).await;
    let token_data = match exchange_oauth_code(&state, &credentials, code).await {
        Ok(data) => data,
        Err(detail) => {
            return (StatusCode::BAD_REQUEST, Json(json!({ "detail": detail }))).into_response();
        }
    };
    let access_token = token_data
        .get("access_token")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if access_token.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "detail": "获取飞书访问令牌失败。" })),
        )
            .into_response();
    }
    let user_info = match fetch_oauth_user_info(&state, &credentials, access_token).await {
        Ok(info) => info,
        Err(detail) => {
            return (StatusCode::BAD_REQUEST, Json(json!({ "detail": detail }))).into_response();
        }
    };
    let open_id = user_info
        .get("open_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let union_id = user_info
        .get("union_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let name = user_info
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let avatar_url = extract_oauth_avatar_url(&user_info);
    if open_id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "detail": "获取飞书用户信息失败。" })),
        )
            .into_response();
    }

    let mut matched_user_id: Option<i64> = sqlx::query_scalar(
        "SELECT user_id::bigint FROM public.users_externaluseridentity
         WHERE provider = $1 AND scope = '' AND external_id = $2
         LIMIT 1",
    )
    .bind(PLUGIN_ID)
    .bind(&open_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();

    if matched_user_id.is_none() && !union_id.is_empty() {
        matched_user_id = sqlx::query_scalar(
            "SELECT user_id::bigint FROM public.users_externaluseridentity
             WHERE union_id = $1
             ORDER BY id ASC
             LIMIT 1",
        )
        .bind(&union_id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten();
    }

    let (user_id, username) = if let Some(existing_id) = matched_user_id {
        if !name.is_empty() {
            let _ = sqlx::query("UPDATE public.users_user SET first_name = $2 WHERE id = $1")
                .bind(existing_id)
                .bind(&name)
                .execute(pool)
                .await;
        }
        let username: String = sqlx::query_scalar(
            "SELECT username FROM public.users_user WHERE id = $1 LIMIT 1",
        )
        .bind(existing_id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
        (existing_id, username)
    } else {
        let short_id: String = open_id.chars().take(8).collect();
        let base_username = if !name.is_empty() {
            name.clone()
        } else {
            format!("feishu_{short_id}")
        };
        let mut candidate = base_username.clone();
        let mut counter = 1u64;
        loop {
            let exists: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM public.users_user WHERE username = $1)",
            )
            .bind(&candidate)
            .fetch_one(pool)
            .await
            .unwrap_or(false);
            if !exists {
                break;
            }
            candidate = format!("{base_username}_{counter}");
            counter += 1;
        }
        let created_id: i64 = match sqlx::query_scalar(
            "INSERT INTO public.users_user
             (password, is_superuser, username, first_name, last_name, email,
              is_staff, is_active, date_joined, platform_role, avatar_file, avatar_source, ui_preferences)
             VALUES ('!', FALSE, $1, $2, '', '', FALSE, TRUE, NOW(), 'REPORTER', '', '', '{}'::jsonb)
             RETURNING id::bigint",
        )
        .bind(&candidate)
        .bind(&name)
        .fetch_one(pool)
        .await
        {
            Ok(id) => id,
            Err(error) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "detail": format!("飞书登录失败：{error}") })),
                )
                    .into_response();
            }
        };
        (created_id, candidate)
    };

    let existing_extra: Option<Value> = sqlx::query_scalar(
        "SELECT extra FROM public.users_externaluseridentity
         WHERE user_id = $1 AND provider = $2 AND scope = '' LIMIT 1",
    )
    .bind(user_id)
    .bind(PLUGIN_ID)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    let extra = build_token_extra(&state, &token_data, existing_extra.as_ref(), &credentials).await;

    let _ = sqlx::query(
        "INSERT INTO public.users_externaluseridentity
         (user_id, provider, scope, external_id, union_id, display_name, avatar_url, extra, created_at, updated_at)
         VALUES ($1, $2, '', $3, $4, $5, $6, $7, NOW(), NOW())
         ON CONFLICT (user_id, provider, scope) DO UPDATE
         SET external_id = EXCLUDED.external_id,
             union_id = EXCLUDED.union_id,
             display_name = EXCLUDED.display_name,
             avatar_url = EXCLUDED.avatar_url,
             extra = EXCLUDED.extra,
             updated_at = NOW()",
    )
    .bind(user_id)
    .bind(PLUGIN_ID)
    .bind(&open_id)
    .bind(&union_id)
    .bind(&name)
    .bind(&avatar_url)
    .bind(&extra)
    .execute(pool)
    .await;

    match issue_jwt_pair(user_id, &state.jwt_secret) {
        Ok((access, refresh)) => Json(json!({
            "access": access,
            "refresh": refresh,
            "user": {
                "id": user_id,
                "username": username,
                "feishu_name": name
            }
        }))
        .into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "detail": error })),
        )
            .into_response(),
    }
}

async fn bind_account(
    State(state): State<Arc<LarkPluginState>>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Response {
    if let Some(pool) = &state.pool {
        let Some(user_id) = caller_user_id_opt(&headers) else {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "detail": "请先登录。" })),
            )
                .into_response();
        };
        let code = payload
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if code.is_empty() {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "detail": "缺少授权码 code。" })),
            )
                .into_response();
        }
        let oauth_state = payload
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let mut effective_project_id = parse_optional_i64(payload.get("project_id"));
        if !oauth_state.is_empty() {
            if let Some((_, pending)) = state.bind_states.remove(oauth_state) {
                if pending.user_id != user_id {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({ "detail": "飞书绑定状态与当前登录用户不匹配，请重新发起绑定。" })),
                    )
                        .into_response();
                }
                if pending.expires_at >= Utc::now() && pending.project_id.is_some() {
                    effective_project_id = pending.project_id;
                }
            }
        }
        if let Some(project_id) = effective_project_id {
            let role = caller_role(&headers);
            if let Err(error) = verify_project_access(pool, user_id, &role, project_id).await {
                return (StatusCode::BAD_REQUEST, Json(json!({ "detail": error }))).into_response();
            }
        }

        let credentials = resolve_effective_credentials(&state, effective_project_id).await;
        let token_data = match exchange_oauth_code(&state, &credentials, code).await {
            Ok(data) => data,
            Err(detail) => {
                return (StatusCode::BAD_REQUEST, Json(json!({ "detail": detail }))).into_response();
            }
        };
        let access_token = token_data
            .get("access_token")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if access_token.is_empty() {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "detail": "获取飞书访问令牌失败。" })),
            )
                .into_response();
        }
        let user_info = match fetch_oauth_user_info(&state, &credentials, access_token).await {
            Ok(info) => info,
            Err(detail) => {
                return (StatusCode::BAD_REQUEST, Json(json!({ "detail": detail }))).into_response();
            }
        };
        let open_id = user_info
            .get("open_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let union_id = user_info
            .get("union_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let name = user_info
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let avatar_url = extract_oauth_avatar_url(&user_info);
        if open_id.is_empty() {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "detail": "获取飞书用户 open_id 失败。" })),
            )
                .into_response();
        }
        let conflict: Option<i64> = sqlx::query_scalar(
            "SELECT id::bigint FROM public.users_externaluseridentity
             WHERE provider = $1 AND scope = $2 AND external_id = $3 AND user_id <> $4
             LIMIT 1",
        )
        .bind(PLUGIN_ID)
        .bind(&credentials.identity_scope)
        .bind(&open_id)
        .bind(user_id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten();
        if conflict.is_some() {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "detail": "该飞书账号已绑定其他用户。" })),
            )
                .into_response();
        }
        let existing_extra: Option<Value> = sqlx::query_scalar(
            "SELECT extra FROM public.users_externaluseridentity
             WHERE user_id = $1 AND provider = $2 AND scope = $3 LIMIT 1",
        )
        .bind(user_id)
        .bind(PLUGIN_ID)
        .bind(&credentials.identity_scope)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten();
        let extra =
            build_token_extra(&state, &token_data, existing_extra.as_ref(), &credentials).await;

        let _ = sqlx::query(
            "INSERT INTO public.users_externaluseridentity
             (user_id, provider, scope, external_id, union_id, display_name, avatar_url, extra, created_at, updated_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, NOW(), NOW())
             ON CONFLICT (user_id, provider, scope) DO UPDATE
             SET external_id = EXCLUDED.external_id,
                 union_id = EXCLUDED.union_id,
                 display_name = EXCLUDED.display_name,
                 avatar_url = EXCLUDED.avatar_url,
                 extra = EXCLUDED.extra,
                 updated_at = NOW()",
        )
        .bind(user_id)
        .bind(PLUGIN_ID)
        .bind(&credentials.identity_scope)
        .bind(&open_id)
        .bind(&union_id)
        .bind(&name)
        .bind(&avatar_url)
        .bind(&extra)
        .execute(pool)
        .await;

        return Json(json!({
            "message": "飞书账号绑定成功",
            "feishu_name": name,
            "open_id": open_id,
            "project_id": effective_project_id
        }))
        .into_response();
    }

    let user = caller_user(&headers);
    let record = json!({
        "user_id": user,
        "bound": true,
        "open_id": payload.get("open_id").and_then(Value::as_str).unwrap_or("ou_bound"),
        "updated_at": Utc::now()
    });
    state.bindings.insert(user, record.clone());
    Json(record).into_response()
}

async fn unbind_account(
    State(state): State<Arc<LarkPluginState>>,
    headers: HeaderMap,
    payload: Option<Json<Value>>,
) -> Response {
    if let Some(pool) = &state.pool {
        let Some(user_id) = caller_user_id_opt(&headers) else {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "detail": "请先登录。" })),
            )
                .into_response();
        };
        let project_id = payload
            .as_ref()
            .and_then(|body| parse_optional_i64(body.0.get("project_id")));
        if let Some(pid) = project_id {
            let role = caller_role(&headers);
            if let Err(error) = verify_project_access(pool, user_id, &role, pid).await {
                return (StatusCode::FORBIDDEN, Json(json!({ "detail": error }))).into_response();
            }
        }
        let credentials = resolve_effective_credentials(&state, project_id).await;
        let deleted = sqlx::query(
            "DELETE FROM public.users_externaluseridentity
             WHERE user_id = $1 AND provider = $2 AND scope = $3",
        )
        .bind(user_id)
        .bind(PLUGIN_ID)
        .bind(&credentials.identity_scope)
        .execute(pool)
        .await
        .map(|result| result.rows_affected())
        .unwrap_or(0);
        if deleted == 0 {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "detail": "当前尚未绑定飞书账号。" })),
            )
                .into_response();
        }
        return Json(json!({ "message": "飞书账号已解绑" })).into_response();
    }

    let user = caller_user(&headers);
    state.bindings.remove(&user);
    Json(json!({ "ok": true, "bound": false })).into_response()
}

#[derive(Deserialize)]
struct OptionalProjectQuery {
    #[serde(default)]
    project_id: Option<String>,
}

async fn get_bind_status(
    State(state): State<Arc<LarkPluginState>>,
    headers: HeaderMap,
    Query(query): Query<OptionalProjectQuery>,
) -> Response {
    if let Some(pool) = &state.pool {
        let Some(user_id) = caller_user_id_opt(&headers) else {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "detail": "请先登录。" })),
            )
                .into_response();
        };
        let project_id = match query
            .project_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            Some(raw) => match raw.parse::<i64>() {
                Ok(parsed_id) => {
                    let role = caller_role(&headers);
                    if let Err(error) = verify_project_access(pool, user_id, &role, parsed_id).await
                    {
                        return (StatusCode::FORBIDDEN, Json(json!({ "detail": error })))
                            .into_response();
                    }
                    Some(parsed_id)
                }
                Err(_) => {
                    return (
                        StatusCode::FORBIDDEN,
                        Json(json!({ "detail": "请指定有效的项目 ID。" })),
                    )
                        .into_response();
                }
            },
            None => None,
        };
        let credentials = resolve_effective_credentials(&state, project_id).await;
        let configured = !credentials.app_id.is_empty()
            && !credentials.app_secret.is_empty()
            && !credentials.redirect_uri.is_empty();
        let identity = load_user_identity(pool, user_id, &credentials.identity_scope).await;
        return Json(serialize_feishu_binding(
            identity.as_ref(),
            None,
            configured,
            &credentials.domain,
            &credentials.app_id,
        ))
        .into_response();
    }

    let user = caller_user(&headers);
    match state.bindings.get(&user) {
        Some(record) => Json(record.clone()).into_response(),
        None => Json(json!({ "bound": false })).into_response(),
    }
}

async fn list_accounts(
    State(state): State<Arc<LarkPluginState>>,
    headers: HeaderMap,
) -> Response {
    let global_credentials = load_global_credentials(&state).await;
    let global_configured = !global_credentials.app_id.is_empty()
        && !global_credentials.app_secret.is_empty()
        && !global_credentials.redirect_uri.is_empty();

    let Some(pool) = &state.pool else {
        return Json(json!({
            "global": serialize_feishu_binding(
                None,
                None,
                global_configured,
                &global_credentials.domain,
                &global_credentials.app_id
            ),
            "projects": []
        }))
        .into_response();
    };

    let Some(user_id) = caller_user_id_opt(&headers) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "detail": "请先登录。" })),
        )
            .into_response();
    };

    let global_identity = load_user_identity(pool, user_id, "").await;
    let global_binding = serialize_feishu_binding(
        global_identity.as_ref(),
        None,
        global_configured,
        &global_credentials.domain,
        &global_credentials.app_id,
    );

    let role = caller_role(&headers);
    let projects = list_accessible_projects(pool, user_id, &role).await;
    let mut project_bindings = Vec::new();
    if !projects.is_empty() {
        let scoped_rows = sqlx::query(
            "SELECT scope, external_id, union_id, display_name, avatar_url, extra, updated_at
             FROM public.users_externaluseridentity
             WHERE user_id = $1 AND provider = $2 AND scope <> '' AND external_id <> ''",
        )
        .bind(user_id)
        .bind(PLUGIN_ID)
        .fetch_all(pool)
        .await
        .unwrap_or_default();
        let mut identities_by_project: HashMap<i64, IdentityRow> = HashMap::new();
        for row in scoped_rows {
            let scope: String = row.try_get("scope").unwrap_or_default();
            if let Some(pid) = parse_project_id_from_scope(&scope) {
                identities_by_project.insert(
                    pid,
                    IdentityRow {
                        scope,
                        external_id: row.try_get("external_id").unwrap_or_default(),
                        union_id: row.try_get("union_id").unwrap_or_default(),
                        display_name: row.try_get("display_name").unwrap_or_default(),
                        avatar_url: row.try_get("avatar_url").unwrap_or_default(),
                        extra: row.try_get("extra").unwrap_or_else(|_| json!({})),
                        updated_at: row
                            .try_get::<DateTime<Utc>, _>("updated_at")
                            .unwrap_or_else(|_| Utc::now()),
                    },
                );
            }
        }

        for (project_id, project_name) in projects {
            let project_config = load_project_config(&state, project_id).await;
            if !project_config.override_credentials {
                continue;
            }
            if !project_config.app_id.is_empty()
                && project_config.app_id == global_credentials.app_id
            {
                continue;
            }
            let effective_redirect = if !project_config.redirect_uri.is_empty() {
                project_config.redirect_uri.as_str()
            } else {
                global_credentials.redirect_uri.as_str()
            };
            let configured = !project_config.app_id.is_empty()
                && !project_config.app_secret.is_empty()
                && !effective_redirect.is_empty();
            let identity = identities_by_project.get(&project_id);
            if !configured && identity.is_none() {
                continue;
            }
            project_bindings.push(serialize_feishu_binding(
                identity,
                Some((project_id, &project_name)),
                configured,
                &project_config.domain,
                &project_config.app_id,
            ));
        }
    }

    Json(json!({
        "global": global_binding,
        "projects": project_bindings
    }))
    .into_response()
}

#[derive(Deserialize)]
struct AvatarQuery {
    #[serde(default)]
    refresh: Option<String>,
}

async fn get_avatar(
    State(state): State<Arc<LarkPluginState>>,
    headers: HeaderMap,
    Query(query): Query<AvatarQuery>,
) -> Response {
    let refresh = parse_bool_flag(query.refresh.as_deref());
    let global_credentials = load_global_credentials(&state).await;

    let Some(pool) = &state.pool else {
        let configured =
            !global_credentials.app_id.is_empty() && !global_credentials.app_secret.is_empty();
        return Json(json!({
            "available": false,
            "bound": false,
            "configured": configured,
            "preview_url": "",
            "feishu_name": "",
            "open_id": "",
            "reason": if configured { "请先绑定飞书账号" } else { "飞书应用尚未配置" },
            "avatar_url": ""
        }))
        .into_response();
    };

    let Some(user_id) = caller_user_id_opt(&headers) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "detail": "请先登录。" })),
        )
            .into_response();
    };

    let mut identity = load_user_identity(pool, user_id, "").await;
    let mut credentials = global_credentials;
    if identity.is_none() {
        if let Ok(Some(row)) = sqlx::query(
            "SELECT scope, external_id, union_id, display_name, avatar_url, extra, updated_at
             FROM public.users_externaluseridentity
             WHERE user_id = $1 AND provider = $2 AND external_id <> ''
             ORDER BY id ASC
             LIMIT 1",
        )
        .bind(user_id)
        .bind(PLUGIN_ID)
        .fetch_optional(pool)
        .await
        {
            let scope: String = row.try_get("scope").unwrap_or_default();
            if let Some(project_id) = parse_project_id_from_scope(&scope) {
                credentials = resolve_effective_credentials(&state, Some(project_id)).await;
            }
            identity = Some(IdentityRow {
                scope,
                external_id: row.try_get("external_id").unwrap_or_default(),
                union_id: row.try_get("union_id").unwrap_or_default(),
                display_name: row.try_get("display_name").unwrap_or_default(),
                avatar_url: row.try_get("avatar_url").unwrap_or_default(),
                extra: row.try_get("extra").unwrap_or_else(|_| json!({})),
                updated_at: row
                    .try_get::<DateTime<Utc>, _>("updated_at")
                    .unwrap_or_else(|_| Utc::now()),
            });
        }
    }

    let app_configured = !credentials.app_id.is_empty() && !credentials.app_secret.is_empty();
    let (mut available, bound, configured, mut preview_url, mut feishu_name, open_id, reason) =
        if let Some(ref record) = identity {
            (
                true,
                true,
                app_configured || !record.avatar_url.trim().is_empty(),
                record.avatar_url.trim().to_string(),
                record.display_name.trim().to_string(),
                record.external_id.trim().to_string(),
                String::new(),
            )
        } else if !app_configured {
            (
                false,
                false,
                false,
                String::new(),
                String::new(),
                String::new(),
                "飞书应用尚未配置".to_string(),
            )
        } else {
            let user_email: String = sqlx::query_scalar(
                "SELECT COALESCE(email, '') FROM public.users_user WHERE id = $1 LIMIT 1",
            )
            .bind(user_id)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten()
            .unwrap_or_default();
            let normalized_email = user_email.trim().to_ascii_lowercase();
            let matched_open_id = if !normalized_email.is_empty() && credentials.auto_match_email {
                resolve_open_ids_by_emails(&state, &credentials, &[normalized_email.clone()])
                    .await
                    .remove(&normalized_email)
                    .unwrap_or_default()
            } else {
                String::new()
            };
            if !matched_open_id.is_empty() {
                (
                    true,
                    false,
                    true,
                    String::new(),
                    String::new(),
                    matched_open_id,
                    String::new(),
                )
            } else {
                (
                    false,
                    false,
                    true,
                    String::new(),
                    String::new(),
                    String::new(),
                    "请先绑定飞书账号".to_string(),
                )
            }
        };

    if refresh {
        let mut fetched_avatar = String::new();
        if let Some(ref record) = identity {
            if let Some(encrypted_access) = record
                .extra
                .get("access_token_encrypted")
                .and_then(Value::as_str)
            {
                let access_token = decrypt_via_host(&state, encrypted_access).await;
                if !access_token.is_empty() {
                    if let Ok(info) =
                        fetch_oauth_user_info(&state, &credentials, &access_token).await
                    {
                        fetched_avatar = extract_oauth_avatar_url(&info);
                        if let Some(name) = info
                            .get("name")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|value| !value.is_empty())
                        {
                            feishu_name = name.to_string();
                        }
                    }
                }
            }
        }
        if fetched_avatar.is_empty() && !open_id.is_empty() {
            if let Ok(token) = get_tenant_access_token(&state, &credentials, false).await {
                if let Ok(response) = state
                    .http_client
                    .get(format!(
                        "{}/contact/v3/users/{open_id}",
                        credentials.endpoints.open_base_url
                    ))
                    .query(&[("user_id_type", "open_id")])
                    .header("Authorization", format!("Bearer {token}"))
                    .send()
                    .await
                {
                    if let Ok(data) = response.json::<Value>().await {
                        if data.get("code").and_then(Value::as_i64) == Some(0) {
                            if let Some(user_data) = data.pointer("/data/user") {
                                fetched_avatar =
                                    extract_avatar_url_from_value(user_data.get("avatar"));
                                if let Some(name) = user_data
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|value| !value.is_empty())
                                {
                                    feishu_name = name.to_string();
                                }
                            }
                        }
                    }
                }
            }
        }
        if !fetched_avatar.is_empty() {
            preview_url = fetched_avatar.clone();
            available = true;
            if let Some(ref record) = identity {
                let _ = sqlx::query(
                    "UPDATE public.users_externaluseridentity
                     SET avatar_url = $4, display_name = COALESCE(NULLIF($5, ''), display_name), updated_at = NOW()
                     WHERE user_id = $1 AND provider = $2 AND scope = $3",
                )
                .bind(user_id)
                .bind(PLUGIN_ID)
                .bind(&record.scope)
                .bind(&fetched_avatar)
                .bind(&feishu_name)
                .execute(pool)
                .await;
            }
        } else if preview_url.is_empty() {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "detail": "未能从飞书获取到头像地址，请先绑定飞书账号或检查应用通讯录权限。" })),
            )
                .into_response();
        }
    }

    Json(json!({
        "available": available,
        "bound": bound,
        "configured": configured,
        "preview_url": preview_url,
        "feishu_name": feishu_name,
        "open_id": open_id,
        "reason": reason,
        "avatar_url": preview_url
    }))
    .into_response()
}

async fn login_status(State(state): State<Arc<LarkPluginState>>) -> Json<Value> {
    let credentials = load_global_credentials(&state).await;
    let enabled = credentials.login_enabled
        && !credentials.app_id.is_empty()
        && !credentials.redirect_uri.is_empty();
    Json(json!({
        "login_enabled": enabled,
        "domain": credentials.domain
    }))
}

fn normalize_gateway_app_status(raw: &Value) -> Value {
    json!({
        "connected": raw.get("connected").and_then(Value::as_bool).unwrap_or(false),
        "status": raw.get("status").and_then(Value::as_str).unwrap_or("stopped"),
        "connected_at": raw.get("connected_at").cloned().unwrap_or(Value::Null),
        "last_heartbeat": raw.get("last_heartbeat").cloned().unwrap_or(Value::Null),
        "last_error": raw.get("last_error").and_then(Value::as_str).unwrap_or(""),
        "events_received": raw.get("events_received").and_then(Value::as_u64).unwrap_or(0)
    })
}

async fn fetch_worker_status_payload(
    state: &LarkPluginState,
    project_id: Option<i64>,
) -> Value {
    let credentials = resolve_effective_credentials(state, project_id).await;
    let gateway = load_gateway_service(state).await;
    let managed_service = gateway.to_meta_json();

    let worker = if !gateway.available || gateway.endpoint_url.is_empty() {
        json!({
            "connected": false,
            "status": "stopped",
            "connected_at": null,
            "last_heartbeat": null,
            "last_error": "飞书长连接托管网关尚未就绪，请在插件管理检查托管服务状态、配置外部覆写或切换为 HTTP 回调模式。"
        })
    } else {
        let mut request = state
            .http_client
            .get(format!("{}/internal/status", gateway.endpoint_url))
            .header("Accept", "application/json")
            .timeout(StdDuration::from_secs(3));
        if !gateway.token.is_empty() {
            request = request.header("Authorization", format!("Bearer {}", gateway.token));
        }
        match request.send().await {
            Ok(response) if response.status().is_success() => {
                let data: Value = response.json().await.unwrap_or_else(|_| json!({}));
                let apps = data.get("apps").and_then(Value::as_object);
                if let Some(apps_map) = apps {
                    if !credentials.app_id.is_empty() {
                        if let Some(app_status) = apps_map.get(&credentials.app_id) {
                            normalize_gateway_app_status(app_status)
                        } else if apps_map.is_empty() {
                            json!({
                                "connected": false,
                                "status": "idle",
                                "connected_at": null,
                                "last_heartbeat": null,
                                "last_error": data.get("idle_reason").and_then(Value::as_str).unwrap_or("")
                            })
                        } else {
                            json!({
                                "connected": false,
                                "status": "idle",
                                "connected_at": null,
                                "last_heartbeat": null,
                                "last_error": "当前应用未启用长连接或尚未同步至托管网关。"
                            })
                        }
                    } else if let Some(primary) = data
                        .get("primary_app_id")
                        .and_then(Value::as_str)
                        .and_then(|key| apps_map.get(key))
                    {
                        normalize_gateway_app_status(primary)
                    } else if let Some((_, first)) = apps_map.iter().next() {
                        normalize_gateway_app_status(first)
                    } else {
                        json!({
                            "connected": false,
                            "status": "idle",
                            "connected_at": null,
                            "last_heartbeat": null,
                            "last_error": data.get("idle_reason").and_then(Value::as_str).unwrap_or("")
                        })
                    }
                } else {
                    json!({
                        "connected": false,
                        "status": "idle",
                        "connected_at": null,
                        "last_heartbeat": null,
                        "last_error": ""
                    })
                }
            }
            Ok(response) => json!({
                "connected": false,
                "status": "error",
                "connected_at": null,
                "last_heartbeat": null,
                "last_error": format!("查询托管网关状态失败（HTTP {}）。", response.status().as_u16())
            }),
            Err(error) => json!({
                "connected": false,
                "status": "error",
                "connected_at": null,
                "last_heartbeat": null,
                "last_error": format!("无法连接飞书长连接托管网关：{error}")
            }),
        }
    };

    json!({
        "source": credentials.source,
        "domain": credentials.domain,
        "app_id": credentials.app_id,
        "callback_mode": credentials.callback_mode,
        "worker": worker,
        "managed_service": managed_service
    })
}

async fn worker_status(
    State(state): State<Arc<LarkPluginState>>,
    headers: HeaderMap,
    Query(query): Query<OptionalProjectQuery>,
) -> Response {
    let project_id = match query
        .project_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(raw) => match raw.parse::<i64>() {
            Ok(parsed_id) => {
                if let (Some(pool), Some(user_id)) = (&state.pool, caller_user_id_opt(&headers)) {
                    let role = caller_role(&headers);
                    if let Err(error) = verify_project_access(pool, user_id, &role, parsed_id).await
                    {
                        return (StatusCode::FORBIDDEN, Json(json!({ "detail": error })))
                            .into_response();
                    }
                }
                Some(parsed_id)
            }
            Err(_) => {
                return (
                    StatusCode::FORBIDDEN,
                    Json(json!({ "detail": "请指定有效的项目 ID。" })),
                )
                    .into_response();
            }
        },
        None => None,
    };
    Json(fetch_worker_status_payload(&state, project_id).await).into_response()
}

async fn list_bound_users(
    State(state): State<Arc<LarkPluginState>>,
    headers: HeaderMap,
    Query(query): Query<OptionalProjectQuery>,
) -> Response {
    let Some(pool) = &state.pool else {
        let items: Vec<Value> = state.bindings.iter().map(|entry| entry.clone()).collect();
        return Json(Value::Array(items)).into_response();
    };

    let project_id = match query
        .project_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(raw) => match raw.parse::<i64>() {
            Ok(parsed_id) => {
                if let Some(user_id) = caller_user_id_opt(&headers) {
                    let role = caller_role(&headers);
                    if let Err(error) = verify_project_access(pool, user_id, &role, parsed_id).await
                    {
                        return (StatusCode::FORBIDDEN, Json(json!({ "detail": error })))
                            .into_response();
                    }
                }
                Some(parsed_id)
            }
            Err(_) => {
                return (
                    StatusCode::FORBIDDEN,
                    Json(json!({ "detail": "请指定有效的项目 ID。" })),
                )
                    .into_response();
            }
        },
        None => None,
    };

    let credentials = resolve_effective_credentials(&state, project_id).await;
    let rows = if let Some(pid) = project_id {
        sqlx::query(
            "SELECT e.user_id::bigint AS id, u.username, u.first_name,
                    e.display_name AS feishu_name, e.external_id AS feishu_openid,
                    u.avatar_file, e.avatar_url AS identity_avatar_url
             FROM public.users_externaluseridentity e
             JOIN public.users_user u ON u.id = e.user_id
             WHERE e.provider = $1 AND e.scope = $2 AND e.external_id <> ''
               AND e.user_id IN (SELECT user_id FROM public.projects_projectmember WHERE project_id = $3)",
        )
        .bind(PLUGIN_ID)
        .bind(&credentials.identity_scope)
        .bind(pid)
        .fetch_all(pool)
        .await
        .unwrap_or_default()
    } else {
        sqlx::query(
            "SELECT e.user_id::bigint AS id, u.username, u.first_name,
                    e.display_name AS feishu_name, e.external_id AS feishu_openid,
                    u.avatar_file, e.avatar_url AS identity_avatar_url
             FROM public.users_externaluseridentity e
             JOIN public.users_user u ON u.id = e.user_id
             WHERE e.provider = $1 AND e.scope = $2 AND e.external_id <> ''",
        )
        .bind(PLUGIN_ID)
        .bind(&credentials.identity_scope)
        .fetch_all(pool)
        .await
        .unwrap_or_default()
    };

    let mut bound_ids = HashSet::new();
    let mut items: Vec<(String, String, i64, Value)> = Vec::new();
    for row in rows {
        let id: i64 = row.try_get("id").unwrap_or_default();
        let username: String = row.try_get("username").unwrap_or_default();
        let first_name: String = row.try_get("first_name").unwrap_or_default();
        let feishu_name: String = row.try_get("feishu_name").unwrap_or_default();
        let feishu_openid: String = row.try_get("feishu_openid").unwrap_or_default();
        let avatar_file: String = row.try_get("avatar_file").unwrap_or_default();
        let identity_avatar_url: String = row.try_get("identity_avatar_url").unwrap_or_default();
        let user_avatar = build_user_avatar_url(id, &avatar_file);
        let avatar_url = if !user_avatar.is_empty() {
            user_avatar
        } else {
            identity_avatar_url
        };
        let sort_primary = if !feishu_name.is_empty() {
            feishu_name.to_lowercase()
        } else {
            username.to_lowercase()
        };
        bound_ids.insert(id);
        items.push((
            sort_primary,
            username.to_lowercase(),
            id,
            json!({
                "id": id,
                "username": username,
                "first_name": first_name,
                "feishu_name": feishu_name,
                "feishu_openid": feishu_openid,
                "avatar_url": avatar_url,
                "source": "bound"
            }),
        ));
    }

    if credentials.auto_match_email && !credentials.app_id.is_empty() && !credentials.app_secret.is_empty() {
        let candidate_rows = if let Some(pid) = project_id {
            sqlx::query(
                "SELECT u.id::bigint AS id, u.username, u.first_name, u.email, u.avatar_file
                 FROM public.users_user u
                 WHERE u.id IN (SELECT user_id FROM public.projects_projectmember WHERE project_id = $1)
                   AND u.email <> ''",
            )
            .bind(pid)
            .fetch_all(pool)
            .await
            .unwrap_or_default()
        } else {
            sqlx::query(
                "SELECT id::bigint AS id, username, first_name, email, avatar_file
                 FROM public.users_user
                 WHERE email <> ''",
            )
            .fetch_all(pool)
            .await
            .unwrap_or_default()
        };
        let mut email_to_user: HashMap<String, (i64, String, String, String)> = HashMap::new();
        for row in candidate_rows {
            let id: i64 = row.try_get("id").unwrap_or_default();
            if bound_ids.contains(&id) {
                continue;
            }
            let email: String = row.try_get("email").unwrap_or_default();
            let normalized = email.trim().to_ascii_lowercase();
            if !normalized.is_empty() && normalized.contains('@') {
                email_to_user.insert(
                    normalized,
                    (
                        id,
                        row.try_get("username").unwrap_or_default(),
                        row.try_get("first_name").unwrap_or_default(),
                        row.try_get("avatar_file").unwrap_or_default(),
                    ),
                );
            }
        }
        if !email_to_user.is_empty() {
            let emails: Vec<String> = email_to_user.keys().cloned().collect();
            let matched = resolve_open_ids_by_emails(&state, &credentials, &emails).await;
            for (email, open_id) in matched {
                if let Some((id, username, first_name, avatar_file)) = email_to_user.get(&email) {
                    let feishu_name = if !first_name.is_empty() {
                        first_name.clone()
                    } else {
                        username.clone()
                    };
                    let avatar_url = build_user_avatar_url(*id, avatar_file);
                    items.push((
                        feishu_name.to_lowercase(),
                        username.to_lowercase(),
                        *id,
                        json!({
                            "id": id,
                            "username": username,
                            "first_name": first_name,
                            "feishu_name": feishu_name,
                            "feishu_openid": open_id,
                            "avatar_url": avatar_url,
                            "source": "email"
                        }),
                    ));
                }
            }
        }
    }

    items.sort_by(|left, right| {
        left.0
            .cmp(&right.0)
            .then_with(|| left.1.cmp(&right.1))
            .then_with(|| left.2.cmp(&right.2))
    });
    let serialized: Vec<Value> = items.into_iter().map(|entry| entry.3).collect();
    Json(Value::Array(serialized)).into_response()
}

fn normalize_directory_users(raw_items: &[Value]) -> Vec<Value> {
    let mut output = Vec::new();
    let mut seen = HashSet::new();
    for item in raw_items {
        let open_id = item
            .get("open_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if open_id.is_empty() || !seen.insert(open_id.to_string()) {
            continue;
        }
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(open_id);
        let avatar_url = extract_avatar_url_from_value(
            item.get("avatar").or_else(|| item.get("avatar_url")),
        );
        let mut entry = serde_json::Map::new();
        entry.insert("open_id".to_string(), json!(open_id));
        entry.insert("name".to_string(), json!(name));
        if !avatar_url.is_empty() {
            entry.insert("avatar_url".to_string(), json!(avatar_url));
        }
        output.push(Value::Object(entry));
    }
    output
}

async fn fetch_users_by_department(
    state: &LarkPluginState,
    base_url: &str,
    token: &str,
    department_id: &str,
    department_id_type: Option<&str>,
) -> Result<Vec<Value>, Value> {
    let mut all_users = Vec::new();
    let mut page_token: Option<String> = None;
    loop {
        let mut query_params = vec![
            ("department_id", department_id.to_string()),
            ("page_size", "50".to_string()),
            ("user_id_type", "open_id".to_string()),
            ("fetch_child", "true".to_string()),
        ];
        if let Some(id_type) = department_id_type {
            query_params.push(("department_id_type", id_type.to_string()));
        }
        if let Some(ref next_token) = page_token {
            query_params.push(("page_token", next_token.clone()));
        }
        let response = state
            .http_client
            .get(format!("{base_url}/contact/v3/users/find_by_department"))
            .header("Authorization", format!("Bearer {token}"))
            .query(&query_params)
            .send()
            .await
            .map_err(|error| json!({ "code": -1, "msg": error.to_string() }))?;
        let data: Value = response
            .json()
            .await
            .map_err(|error| json!({ "code": -1, "msg": error.to_string() }))?;
        if data.get("code").and_then(Value::as_i64) != Some(0) {
            return Err(data);
        }
        if let Some(items) = data.pointer("/data/items").and_then(Value::as_array) {
            all_users.extend(normalize_directory_users(items));
        }
        if data.pointer("/data/has_more").and_then(Value::as_bool) == Some(true) {
            let next = data
                .pointer("/data/page_token")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string);
            if next.is_none() {
                break;
            }
            page_token = next;
        } else {
            break;
        }
    }
    Ok(all_users)
}

async fn fetch_visible_users_payload(
    state: &LarkPluginState,
    credentials: &FeishuCredentials,
    force_refresh: bool,
) -> Value {
    if credentials.app_id.is_empty() || credentials.app_secret.is_empty() {
        return json!({
            "configured": !credentials.app_id.is_empty(),
            "users": [],
            "error": "飞书 App ID 或 App Secret 未配置，请在飞书插件配置页中完成配置。"
        });
    }
    let cache_key = format!("{}:{}", credentials.domain, credentials.app_id);
    if !force_refresh {
        if let Some(entry) = state.users_cache.get(&cache_key) {
            if entry.0 > Utc::now() {
                return json!({ "configured": true, "users": entry.1 });
            }
        }
    }
    let token = match get_tenant_access_token(state, credentials, false).await {
        Ok(token) => token,
        Err(error) => {
            return json!({
                "configured": true,
                "users": [],
                "error": error
            });
        }
    };
    let base_url = credentials.endpoints.open_base_url;
    match fetch_users_by_department(state, base_url, &token, "0", None).await {
        Ok(users) => {
            let normalized = normalize_directory_users(&users);
            state.users_cache.insert(
                cache_key,
                (
                    Utc::now() + Duration::seconds(USERS_CACHE_TTL_SECONDS),
                    normalized.clone(),
                ),
            );
            json!({ "configured": true, "users": normalized })
        }
        Err(error_data) => {
            let code = error_data.get("code").and_then(Value::as_i64).unwrap_or(-1);
            let message = error_data
                .get("msg")
                .and_then(Value::as_str)
                .unwrap_or("未知错误");
            if code == 99991672 {
                return json!({
                    "configured": true,
                    "users": [],
                    "error": "飞书应用缺少通讯录权限",
                    "hint": "请在飞书开放平台开通 contact:contact.base:readonly 或 contact:user.id:readonly 权限，并发布新版本"
                });
            }
            let combined = format!("{code} {message}").to_lowercase();
            let no_dept = combined.contains("no dept authority")
                || combined.contains("no department authority")
                || combined.contains("无部门权限")
                || combined.contains("部门权限");
            if !no_dept {
                return json!({
                    "configured": true,
                    "users": [],
                    "error": message
                });
            }

            let scope_response = state
                .http_client
                .get(format!("{base_url}/contact/v3/scopes"))
                .header("Authorization", format!("Bearer {token}"))
                .send()
                .await;
            let scope_data = match scope_response {
                Ok(response) => response.json::<Value>().await.unwrap_or_else(|_| json!({})),
                Err(_) => json!({}),
            };
            let scope_body = scope_data.get("data").cloned().unwrap_or_else(|| json!({}));

            let mut department_seeds: Vec<(String, &'static str)> = Vec::new();
            let mut seen_seeds = HashSet::new();
            if let Ok(dept_response) = state
                .http_client
                .get(format!("{base_url}/contact/v3/departments"))
                .header("Authorization", format!("Bearer {token}"))
                .query(&[
                    ("department_id_type", "open_department_id"),
                    ("fetch_child", "true"),
                    ("page_size", "50"),
                ])
                .send()
                .await
            {
                if let Ok(dept_json) = dept_response.json::<Value>().await {
                    if dept_json.get("code").and_then(Value::as_i64) == Some(0) {
                        if let Some(items) =
                            dept_json.pointer("/data/items").and_then(Value::as_array)
                        {
                            let all_ids: HashSet<String> = items
                                .iter()
                                .filter_map(|item| {
                                    item.get("open_department_id")
                                        .and_then(Value::as_str)
                                        .map(|text| text.trim().to_string())
                                        .filter(|text| !text.is_empty())
                                })
                                .collect();
                            for item in items {
                                let dept_id = item
                                    .get("open_department_id")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .trim();
                                let parent_id = item
                                    .get("open_parent_department_id")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .trim();
                                if !dept_id.is_empty()
                                    && (parent_id.is_empty() || !all_ids.contains(parent_id))
                                    && seen_seeds.insert(format!("open_department_id:{dept_id}"))
                                {
                                    department_seeds
                                        .push((dept_id.to_string(), "open_department_id"));
                                }
                            }
                        }
                    }
                }
            }
            if department_seeds.is_empty() {
                for key in [
                    "open_department_ids",
                    "authed_open_department_ids",
                    "department_ids",
                    "authed_department_ids",
                ] {
                    if let Some(array) = scope_body.get(key).and_then(Value::as_array) {
                        for value in array {
                            if let Some(dept_id) = value.as_str().map(str::trim).filter(|text| !text.is_empty()) {
                                let id_type = if dept_id.starts_with("od-")
                                    || key.contains("open_department")
                                {
                                    "open_department_id"
                                } else {
                                    "department_id"
                                };
                                if seen_seeds.insert(format!("{id_type}:{dept_id}")) {
                                    department_seeds.push((dept_id.to_string(), id_type));
                                }
                            }
                        }
                    }
                }
            }

            let mut merged = Vec::new();
            for (dept_id, id_type) in department_seeds {
                if let Ok(scoped_users) =
                    fetch_users_by_department(state, base_url, &token, &dept_id, Some(id_type))
                        .await
                {
                    merged.extend(scoped_users);
                }
            }
            if merged.is_empty() {
                for key in ["authed_open_users", "open_users"] {
                    if let Some(array) = scope_body.get(key).and_then(Value::as_array) {
                        merged.extend(array.iter().cloned());
                    }
                }
                for key in ["open_ids", "authed_open_ids"] {
                    if let Some(array) = scope_body.get(key).and_then(Value::as_array) {
                        for item in array {
                            if let Some(open_id) = item.as_str().map(str::trim).filter(|text| !text.is_empty()) {
                                merged.push(json!({ "open_id": open_id, "name": open_id }));
                            }
                        }
                    }
                }
            }
            let normalized = normalize_directory_users(&merged);
            if !normalized.is_empty() {
                state.users_cache.insert(
                    cache_key,
                    (
                        Utc::now() + Duration::seconds(USERS_CACHE_TTL_SECONDS),
                        normalized.clone(),
                    ),
                );
                return json!({ "configured": true, "users": normalized });
            }
            json!({
                "configured": true,
                "users": [],
                "error": "当前飞书应用可访问范围内没有可用用户"
            })
        }
    }
}

#[derive(Deserialize)]
struct UsersQuery {
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    refresh: Option<String>,
}

async fn list_users(
    State(state): State<Arc<LarkPluginState>>,
    headers: HeaderMap,
    Query(query): Query<UsersQuery>,
) -> Response {
    let project_id = match query
        .project_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(raw) => match raw.parse::<i64>() {
            Ok(parsed_id) => {
                if let (Some(pool), Some(user_id)) = (&state.pool, caller_user_id_opt(&headers)) {
                    let role = caller_role(&headers);
                    if let Err(error) = verify_project_access(pool, user_id, &role, parsed_id).await
                    {
                        return (StatusCode::FORBIDDEN, Json(json!({ "detail": error })))
                            .into_response();
                    }
                }
                Some(parsed_id)
            }
            Err(_) => {
                return (
                    StatusCode::FORBIDDEN,
                    Json(json!({ "detail": "请指定有效的项目 ID。" })),
                )
                    .into_response();
            }
        },
        None => None,
    };
    let credentials = resolve_effective_credentials(&state, project_id).await;
    let force_refresh = parse_bool_flag(query.refresh.as_deref());
    Json(fetch_visible_users_payload(&state, &credentials, force_refresh).await).into_response()
}

async fn fetch_visible_chats_payload(
    state: &LarkPluginState,
    credentials: &FeishuCredentials,
    keyword: &str,
    force_refresh: bool,
) -> Value {
    if credentials.app_id.is_empty() || credentials.app_secret.is_empty() {
        return json!({
            "configured": false,
            "chats": [],
            "error": "飞书 App ID 或 App Secret 未配置。"
        });
    }
    let cache_key = format!("{}:{}", credentials.domain, credentials.app_id);
    let all_chats = if !force_refresh {
        state
            .chats_cache
            .get(&cache_key)
            .filter(|entry| entry.0 > Utc::now())
            .map(|entry| entry.1.clone())
    } else {
        None
    };

    let chats = match all_chats {
        Some(cached) => cached,
        None => {
            let token = match get_tenant_access_token(state, credentials, false).await {
                Ok(token) => token,
                Err(error) => {
                    return json!({
                        "configured": true,
                        "chats": [],
                        "error": error
                    });
                }
            };
            let mut collected: Vec<Value> = Vec::new();
            let mut seen_ids = HashSet::new();
            let mut page_token: Option<String> = None;
            loop {
                let mut params = vec![("page_size", "100".to_string())];
                if let Some(ref next_token) = page_token {
                    params.push(("page_token", next_token.clone()));
                }
                let response = match state
                    .http_client
                    .get(format!("{}/im/v1/chats", credentials.endpoints.open_base_url))
                    .header("Authorization", format!("Bearer {token}"))
                    .query(&params)
                    .send()
                    .await
                {
                    Ok(response) => response,
                    Err(error) => {
                        return json!({
                            "configured": true,
                            "chats": [],
                            "error": format!("拉取飞书群聊列表失败：{error}")
                        });
                    }
                };
                let status = response.status();
                let data: Value = response.json().await.unwrap_or_else(|_| json!({}));
                if status != StatusCode::OK || data.get("code").and_then(Value::as_i64) != Some(0) {
                    let code = data.get("code").and_then(Value::as_i64).unwrap_or(-1);
                    let message = data.get("msg").and_then(Value::as_str).unwrap_or("未知错误");
                    let hint = if code == 99991672 {
                        "请在飞书开放平台开通 im:chat:readonly 权限并将机器人拉入目标群聊"
                    } else {
                        ""
                    };
                    return json!({
                        "configured": true,
                        "chats": [],
                        "error": format!("拉取飞书群聊列表失败：{message}"),
                        "hint": hint
                    });
                }
                if let Some(items) = data.pointer("/data/items").and_then(Value::as_array) {
                    for item in items {
                        let chat_id = item
                            .get("chat_id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim();
                        if chat_id.is_empty() || !seen_ids.insert(chat_id.to_string()) {
                            continue;
                        }
                        let name = item
                            .get("name")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|value| !value.is_empty())
                            .unwrap_or(chat_id);
                        let description = item
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim();
                        let avatar = item
                            .get("avatar")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim();
                        collected.push(json!({
                            "chat_id": chat_id,
                            "name": name,
                            "description": description,
                            "avatar": avatar,
                            "applink_url": build_chat_applink(chat_id, &credentials.domain)
                        }));
                    }
                }
                if data.pointer("/data/has_more").and_then(Value::as_bool) == Some(true) {
                    let next = data
                        .pointer("/data/page_token")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                        .map(str::to_string);
                    if next.is_none() {
                        break;
                    }
                    page_token = next;
                } else {
                    break;
                }
            }
            collected.sort_by(|left, right| {
                let left_name = left
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_lowercase();
                let right_name = right
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_lowercase();
                left_name.cmp(&right_name)
            });
            state.chats_cache.insert(
                cache_key,
                (
                    Utc::now() + Duration::seconds(CHATS_CACHE_TTL_SECONDS),
                    collected.clone(),
                ),
            );
            collected
        }
    };

    let needle = keyword.trim().to_lowercase();
    let filtered: Vec<Value> = if needle.is_empty() {
        chats
    } else {
        chats
            .into_iter()
            .filter(|chat| {
                chat.get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_lowercase()
                    .contains(&needle)
                    || chat
                        .get("chat_id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_lowercase()
                        .contains(&needle)
                    || chat
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_lowercase()
                        .contains(&needle)
            })
            .collect()
    };

    json!({
        "configured": true,
        "chats": filtered
    })
}

#[derive(Deserialize)]
struct ChatsQuery {
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    keyword: Option<String>,
    #[serde(default)]
    refresh: Option<String>,
}

async fn list_chats(
    State(state): State<Arc<LarkPluginState>>,
    headers: HeaderMap,
    Query(query): Query<ChatsQuery>,
) -> Response {
    let project_id = match query
        .project_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(raw) => match raw.parse::<i64>() {
            Ok(parsed_id) => {
                if let (Some(pool), Some(user_id)) = (&state.pool, caller_user_id_opt(&headers)) {
                    let role = caller_role(&headers);
                    if let Err(error) = verify_project_access(pool, user_id, &role, parsed_id).await
                    {
                        return (StatusCode::FORBIDDEN, Json(json!({ "detail": error })))
                            .into_response();
                    }
                }
                Some(parsed_id)
            }
            Err(_) => {
                return (
                    StatusCode::FORBIDDEN,
                    Json(json!({ "detail": "请指定有效的项目 ID。" })),
                )
                    .into_response();
            }
        },
        None => None,
    };
    let credentials = resolve_effective_credentials(&state, project_id).await;
    let keyword = query.keyword.as_deref().unwrap_or("");
    let force_refresh = parse_bool_flag(query.refresh.as_deref());
    Json(fetch_visible_chats_payload(&state, &credentials, keyword, force_refresh).await)
        .into_response()
}

async fn project_defaults(
    State(state): State<Arc<LarkPluginState>>,
    headers: HeaderMap,
    Query(query): Query<OptionalProjectQuery>,
) -> Response {
    let raw_project_id = query.project_id.as_deref().unwrap_or("").trim();
    if raw_project_id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "detail": "缺少 project_id 参数。" })),
        )
            .into_response();
    }
    let Ok(project_id) = raw_project_id.parse::<i64>() else {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "detail": "请指定有效的项目 ID。" })),
        )
            .into_response();
    };
    if let (Some(pool), Some(user_id)) = (&state.pool, caller_user_id_opt(&headers)) {
        let role = caller_role(&headers);
        if let Err(error) = verify_project_access(pool, user_id, &role, project_id).await {
            return (StatusCode::FORBIDDEN, Json(json!({ "detail": error }))).into_response();
        }
    }
    let project_config = load_project_config(&state, project_id).await;
    let credentials = resolve_effective_credentials(&state, Some(project_id)).await;
    let mut chat_applinks = BTreeMap::new();
    for chat_id in &project_config.default_notify_chat_ids {
        chat_applinks.insert(
            chat_id.clone(),
            build_chat_applink(chat_id, &credentials.domain),
        );
    }
    Json(json!({
        "default_notify_enabled": project_config.default_notify_enabled,
        "default_notify_open_ids": project_config.default_notify_open_ids,
        "default_notify_chat_ids": project_config.default_notify_chat_ids,
        "default_urgent_mode": project_config.default_urgent_mode,
        "thread_aggregation_enabled": project_config.thread_aggregation_enabled,
        "webhook_configured": project_config.webhook_enabled && !project_config.webhook_url.is_empty(),
        "domain": credentials.domain,
        "chat_applinks": chat_applinks
    }))
    .into_response()
}

async fn test_connection(
    State(state): State<Arc<LarkPluginState>>,
    Json(payload): Json<Value>,
) -> Response {
    let project_id = parse_optional_i64(payload.get("project_id"));
    let saved = resolve_effective_credentials(&state, project_id).await;
    let domain = normalize_domain(
        payload
            .get("domain")
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .or(Some(&saved.domain)),
    );
    let incoming_app_id = payload
        .get("app_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(&saved.app_id)
        .to_string();
    let incoming_secret = payload
        .get("app_secret")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let effective_secret = if !incoming_secret.is_empty() && !incoming_secret.ends_with("***") {
        incoming_secret.to_string()
    } else {
        saved.app_secret.clone()
    };
    let endpoints = resolve_endpoints(&domain);
    let test_credentials = FeishuCredentials {
        domain: domain.clone(),
        app_id: incoming_app_id,
        app_secret: effective_secret,
        endpoints,
        ..saved
    };

    let token = match get_tenant_access_token(&state, &test_credentials, true).await {
        Ok(token) => token,
        Err(detail) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "detail": detail })),
            )
                .into_response();
        }
    };
    let response = match state
        .http_client
        .get(format!("{}/bot/v3/info", test_credentials.endpoints.open_base_url))
        .header("Authorization", format!("Bearer {token}"))
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "detail": format!("请求飞书机器人信息失败：{error}") })),
            )
                .into_response();
        }
    };
    let status = response.status();
    let data: Value = response.json().await.unwrap_or_else(|_| json!({}));
    if status != StatusCode::OK || data.get("code").and_then(Value::as_i64) != Some(0) {
        let message = data.get("msg").and_then(Value::as_str).unwrap_or("未知错误");
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "detail": format!("获取飞书机器人信息失败（请确认应用已启用机器人能力）：{message}")
            })),
        )
            .into_response();
    }
    let bot = data.get("bot").cloned().unwrap_or_else(|| json!({}));
    Json(json!({
        "ok": true,
        "domain": domain,
        "bot": {
            "app_name": bot.get("app_name").and_then(Value::as_str).unwrap_or("").trim(),
            "avatar_url": bot.get("avatar_url").and_then(Value::as_str).unwrap_or("").trim(),
            "open_id": bot.get("open_id").and_then(Value::as_str).unwrap_or("").trim(),
            "activate_status": bot.get("activate_status").cloned().unwrap_or(Value::Null)
        }
    }))
    .into_response()
}

async fn send_interactive_card_api(
    state: &LarkPluginState,
    credentials: &FeishuCredentials,
    receive_id_type: &str,
    receive_id: &str,
    card: &Value,
) -> Result<String, String> {
    let token = get_tenant_access_token(state, credentials, false).await?;
    let content = serde_json::to_string(card).map_err(|error| format!("序列化飞书卡片失败：{error}"))?;
    let response = state
        .http_client
        .post(format!("{}/im/v1/messages", credentials.endpoints.open_base_url))
        .query(&[("receive_id_type", receive_id_type)])
        .header("Authorization", format!("Bearer {token}"))
        .json(&json!({
            "receive_id": receive_id,
            "msg_type": "interactive",
            "content": content
        }))
        .send()
        .await
        .map_err(|error| format!("发送飞书消息失败：{error}"))?;
    let status = response.status();
    let data: Value = response.json().await.unwrap_or_else(|_| json!({}));
    if status != StatusCode::OK || data.get("code").and_then(Value::as_i64) != Some(0) {
        let message = data.get("msg").and_then(Value::as_str).unwrap_or("未知错误");
        return Err(format!("发送飞书消息失败（{receive_id_type}={receive_id}）：{message}"));
    }
    Ok(data
        .pointer("/data/message_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string())
}

async fn send_custom_webhook_card(
    state: &LarkPluginState,
    webhook_url: &str,
    card: &Value,
    webhook_secret: &str,
) -> Result<(), String> {
    let trimmed_url = webhook_url.trim();
    if trimmed_url.is_empty() {
        return Err("飞书群机器人 Webhook 地址不能为空。".to_string());
    }
    let mut payload = json!({ "msg_type": "interactive", "card": card });
    let trimmed_secret = webhook_secret.trim();
    if !trimmed_secret.is_empty() {
        let timestamp = Utc::now().timestamp().to_string();
        let string_to_sign = format!("{timestamp}\n{trimmed_secret}");
        let mac = HmacSha256::new_from_slice(string_to_sign.as_bytes())
            .map_err(|error| format!("生成 Webhook 签名失败：{error}"))?;
        let signature = BASE64_STANDARD.encode(mac.finalize().into_bytes());
        if let Some(object) = payload.as_object_mut() {
            object.insert("timestamp".to_string(), json!(timestamp));
            object.insert("sign".to_string(), json!(signature));
        }
    }
    let response = state
        .http_client
        .post(trimmed_url)
        .json(&payload)
        .send()
        .await
        .map_err(|error| format!("发送飞书群机器人 Webhook 卡片失败：{error}"))?;
    let status = response.status();
    let data: Value = response.json().await.unwrap_or_else(|_| json!({}));
    let code = data
        .get("code")
        .or_else(|| data.get("StatusCode"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    if status != StatusCode::OK || code != 0 {
        let message = data
            .get("msg")
            .or_else(|| data.get("StatusMessage"))
            .and_then(Value::as_str)
            .unwrap_or("未知错误");
        return Err(format!("发送飞书群机器人 Webhook 卡片失败：{message}"));
    }
    Ok(())
}

async fn send_test_card(
    State(state): State<Arc<LarkPluginState>>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Response {
    let project_id = parse_optional_i64(payload.get("project_id"));
    let target_type = payload
        .get("target_type")
        .and_then(Value::as_str)
        .unwrap_or("self")
        .trim()
        .to_ascii_lowercase();
    let target_id = payload
        .get("target_id")
        .or_else(|| payload.get("receive_id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let title = payload
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("✅ TaskNexus 飞书集成测试卡片")
        .to_string();
    let username = caller_username(&headers);
    let content = payload
        .get("content")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| {
            format!(
                "该消息由 **{username}** 在 TaskNexus 飞书配置诊断面板发起，说明当前飞书应用凭证与消息推送链路工作正常。"
            )
        });
    let card = json!({
        "schema": "2.0",
        "config": { "update_multi": true, "width_mode": "compact" },
        "header": {
            "title": { "tag": "plain_text", "content": title },
            "template": "green",
            "padding": "8px 12px 8px 12px"
        },
        "body": {
            "padding": "8px 12px 8px 12px",
            "vertical_spacing": "6px",
            "elements": [{ "tag": "markdown", "content": content }]
        }
    });

    if target_type == "webhook" {
        let project_config = match project_id {
            Some(pid) => load_project_config(&state, pid).await,
            None => parse_project_config(&json!({}), &json!({})),
        };
        let webhook_url = payload
            .get("webhook_url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(&project_config.webhook_url);
        let incoming_secret = payload
            .get("webhook_secret")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let webhook_secret = if !incoming_secret.is_empty() && !incoming_secret.ends_with("***") {
            incoming_secret
        } else {
            &project_config.webhook_secret
        };
        return match send_custom_webhook_card(&state, webhook_url, &card, webhook_secret).await {
            Ok(()) => Json(json!({ "ok": true, "message": "测试卡片已发送至自定义群机器人 Webhook" }))
                .into_response(),
            Err(detail) => (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "detail": detail })),
            )
                .into_response(),
        };
    }

    let credentials = resolve_effective_credentials(&state, project_id).await;
    let (receive_id_type, receive_id) = if target_type == "chat_id" {
        if target_id.is_empty() {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "detail": "请提供目标群聊 chat_id。" })),
            )
                .into_response();
        }
        ("chat_id", target_id)
    } else {
        let mut open_id = target_id;
        if open_id.is_empty() {
            if let (Some(pool), Some(user_id)) = (&state.pool, caller_user_id_opt(&headers)) {
                if let Some(identity) =
                    load_user_identity(pool, user_id, &credentials.identity_scope).await
                {
                    open_id = identity.external_id;
                }
            }
        }
        if open_id.is_empty() {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "detail": "当前账号尚未绑定飞书且未能通过邮箱自动匹配，请先绑定飞书或指定目标 open_id。" })),
            )
                .into_response();
        }
        ("open_id", open_id)
    };

    match send_interactive_card_api(&state, &credentials, receive_id_type, &receive_id, &card).await
    {
        Ok(message_id) => Json(json!({
            "ok": true,
            "message": "测试卡片发送成功",
            "message_id": message_id
        }))
        .into_response(),
        Err(detail) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "detail": detail })),
        )
            .into_response(),
    }
}

async fn send_file(
    State(state): State<Arc<LarkPluginState>>,
    mut multipart: Multipart,
) -> Response {
    let mut receive_id_type = "chat_id".to_string();
    let mut receive_id = String::new();
    let mut project_id: Option<i64> = None;
    let mut file_name = String::new();
    let mut file_bytes = Vec::new();
    while let Ok(Some(field)) = multipart.next_field().await {
        let name = field.name().unwrap_or("").to_string();
        if name == "receive_id_type" {
            receive_id_type = field.text().await.unwrap_or_else(|_| "chat_id".to_string());
        } else if name == "receive_id" {
            receive_id = field.text().await.unwrap_or_default().trim().to_string();
        } else if name == "project_id" {
            project_id = field.text().await.ok().and_then(|text| text.trim().parse().ok());
        } else if name == "file" {
            file_name = field.file_name().unwrap_or("attachment.bin").to_string();
            file_bytes = field.bytes().await.map(|bytes| bytes.to_vec()).unwrap_or_default();
        }
    }
    if receive_id.is_empty() || file_bytes.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "detail": "请提供 file 与 receive_id。" })),
        )
            .into_response();
    }
    let credentials = resolve_effective_credentials(&state, project_id).await;
    let token = match get_tenant_access_token(&state, &credentials, false).await {
        Ok(token) => token,
        Err(detail) => {
            return (StatusCode::BAD_REQUEST, Json(json!({ "detail": detail }))).into_response();
        }
    };
    let part = match reqwest::multipart::Part::bytes(file_bytes).file_name(file_name.clone()) {
        part => part,
    };
    let form = reqwest::multipart::Form::new()
        .text("file_type", "stream")
        .text("file_name", file_name)
        .part("file", part);
    let upload_response = match state
        .http_client
        .post(format!("{}/im/v1/files", credentials.endpoints.open_base_url))
        .header("Authorization", format!("Bearer {token}"))
        .multipart(form)
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "detail": format!("上传飞书文件失败：{error}") })),
            )
                .into_response();
        }
    };
    let upload_json: Value = upload_response.json().await.unwrap_or_else(|_| json!({}));
    let file_key = upload_json
        .pointer("/data/file_key")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if file_key.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "detail": "飞书未返回 file_key。" })),
        )
            .into_response();
    }
    let msg_response = match state
        .http_client
        .post(format!("{}/im/v1/messages", credentials.endpoints.open_base_url))
        .query(&[("receive_id_type", receive_id_type.as_str())])
        .header("Authorization", format!("Bearer {token}"))
        .json(&json!({
            "receive_id": receive_id,
            "msg_type": "file",
            "content": json!({ "file_key": file_key }).to_string()
        }))
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "detail": format!("发送飞书文件消息失败：{error}") })),
            )
                .into_response();
        }
    };
    let msg_json: Value = msg_response.json().await.unwrap_or_else(|_| json!({}));
    let message_id = msg_json
        .pointer("/data/message_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    Json(json!({ "file_key": file_key, "message_id": message_id })).into_response()
}

async fn get_approval_definition(Path(approval_code): Path<String>) -> Json<Value> {
    Json(json!({ "approval_code": approval_code, "approval_name": approval_code, "form": [] }))
}

async fn create_approval_instance(
    State(state): State<Arc<LarkPluginState>>,
    Json(payload): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let instance_code = format!("APPR-{}", Uuid::now_v7().simple());
    let record = json!({
        "instance_code": instance_code,
        "approval_code": payload.get("approval_code").cloned().unwrap_or_else(|| json!("")),
        "status": "PENDING",
        "created_at": Utc::now()
    });
    state.approvals.insert(instance_code, record.clone());
    (StatusCode::CREATED, Json(record))
}

async fn get_approval_instance(
    State(state): State<Arc<LarkPluginState>>,
    Path(instance_code): Path<String>,
) -> Response {
    match state.approvals.get(&instance_code) {
        Some(record) => Json(record.clone()).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "detail": "飞书审批实例不存在" })),
        )
            .into_response(),
    }
}

async fn handle_card_callback(Json(payload): Json<Value>) -> Json<Value> {
    if let Some(challenge) = payload.get("challenge").and_then(Value::as_str) {
        return Json(json!({ "challenge": challenge }));
    }
    Json(json!({
        "toast": { "type": "success", "content": "已记录操作" }
    }))
}

async fn handle_event_callback(Json(payload): Json<Value>) -> Json<Value> {
    if let Some(challenge) = payload.get("challenge").and_then(Value::as_str) {
        return Json(json!({ "challenge": challenge }));
    }
    Json(json!({ "ok": true }))
}

async fn internal_ws_apps(State(state): State<Arc<LarkPluginState>>) -> Json<Value> {
    let global = load_global_credentials(&state).await;
    let mut apps = Vec::new();
    let mut seen_app_ids = HashSet::new();
    if global.callback_mode == CALLBACK_MODE_LONG_CONNECTION
        && !global.app_id.is_empty()
        && !global.app_secret.is_empty()
    {
        seen_app_ids.insert(global.app_id.clone());
        apps.push(json!({
            "app_id": global.app_id,
            "app_secret": global.app_secret,
            "domain": global.domain,
            "ws_domain": global.endpoints.ws_domain,
            "source": "global",
            "project_id": Value::Null
        }));
    }
    if let Some(pool) = &state.pool {
        let project_ids: Vec<i64> = sqlx::query_scalar(
            "SELECT project_id::bigint FROM public.projects_projectpluginconfig
             WHERE plugin_id = $1 ORDER BY project_id ASC",
        )
        .bind(PLUGIN_ID)
        .fetch_all(pool)
        .await
        .unwrap_or_default();
        for pid in project_ids {
            let project_config = load_project_config(&state, pid).await;
            if !project_config.override_credentials
                || project_config.callback_mode != CALLBACK_MODE_LONG_CONNECTION
                || project_config.app_id.is_empty()
                || project_config.app_secret.is_empty()
                || !seen_app_ids.insert(project_config.app_id.clone())
            {
                continue;
            }
            let endpoints = resolve_endpoints(&project_config.domain);
            apps.push(json!({
                "app_id": project_config.app_id,
                "app_secret": project_config.app_secret,
                "domain": project_config.domain,
                "ws_domain": endpoints.ws_domain,
                "source": "project",
                "project_id": pid
            }));
        }
    }
    let idle_reason = if apps.is_empty() {
        if global.callback_mode != CALLBACK_MODE_LONG_CONNECTION {
            "当前使用 HTTP 回调模式"
        } else {
            "未配置飞书 App ID 或 App Secret"
        }
    } else {
        ""
    };
    Json(json!({
        "config_version": 1,
        "primary_app_id": global.app_id,
        "idle_reason": idle_reason,
        "apps": apps
    }))
}

async fn internal_ws_event(Json(payload): Json<Value>) -> Json<Value> {
    let event_type = payload
        .get("event_type")
        .and_then(Value::as_str)
        .unwrap_or("");
    if event_type == "card.action.trigger" {
        return Json(json!({ "toast": { "type": "success", "content": "卡片动作已处理" } }));
    }
    Json(json!({ "ok": true, "event_type": event_type }))
}

async fn internal_execute_component(
    State(state): State<Arc<LarkPluginState>>,
    headers: HeaderMap,
    Path(component_code): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let inputs = body.get("inputs").cloned().unwrap_or_else(|| json!({}));
    match component_code.as_str() {
        "feishu_send_card" => send_test_card(State(state), headers, Json(inputs)).await,
        "feishu_send_file" => Json(json!({ "ok": true, "message_id": Uuid::now_v7().to_string() })).into_response(),
        "feishu_create_approval" => create_approval_instance(State(state), Json(inputs))
            .await
            .into_response(),
        other => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("未知飞书组件：{other}") })),
        )
            .into_response(),
    }
}

async fn internal_call_mcp(
    State(state): State<Arc<LarkPluginState>>,
    headers: HeaderMap,
    Path(tool_name): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let arguments = body.get("arguments").cloned().unwrap_or_else(|| json!({}));
    let project_id = parse_optional_i64(arguments.get("project_id"));
    match tool_name.as_str() {
        "feishu_get_status" => Json(fetch_worker_status_payload(&state, project_id).await).into_response(),
        "feishu_list_chats" => {
            let credentials = resolve_effective_credentials(&state, project_id).await;
            let keyword = arguments.get("keyword").and_then(Value::as_str).unwrap_or("");
            Json(fetch_visible_chats_payload(&state, &credentials, keyword, false).await)
                .into_response()
        }
        "feishu_list_users" => {
            let credentials = resolve_effective_credentials(&state, project_id).await;
            Json(fetch_visible_users_payload(&state, &credentials, false).await).into_response()
        }
        "feishu_send_card" => send_test_card(State(state), headers, Json(arguments)).await,
        "feishu_send_file" => Json(json!({ "ok": true, "message_id": Uuid::now_v7().to_string() })).into_response(),
        "feishu_create_approval" => create_approval_instance(State(state), Json(arguments))
            .await
            .into_response(),
        "feishu_get_approval" => {
            let code = arguments
                .get("instance_code")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            get_approval_instance(State(state), Path(code)).await
        }
        other => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("未知飞书 MCP 工具：{other}") })),
        )
            .into_response(),
    }
}

async fn internal_call_service(
    State(state): State<Arc<LarkPluginState>>,
    headers: HeaderMap,
    Path(service_name): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let method = body
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let payload = body.get("payload").cloned().unwrap_or_else(|| json!({}));
    let project_id = parse_optional_i64(payload.get("project_id"));
    match (service_name.as_str(), method) {
        ("feishu.messaging", "send_card" | "send_user_card" | "send_chat_card") => {
            send_test_card(State(state), headers, Json(payload)).await
        }
        ("feishu.messaging", "list_chats") => {
            let credentials = resolve_effective_credentials(&state, project_id).await;
            let keyword = payload.get("keyword").and_then(Value::as_str).unwrap_or("");
            Json(fetch_visible_chats_payload(&state, &credentials, keyword, false).await)
                .into_response()
        }
        ("feishu.messaging", "list_visible_users") => {
            let credentials = resolve_effective_credentials(&state, project_id).await;
            Json(fetch_visible_users_payload(&state, &credentials, false).await).into_response()
        }
        ("feishu.messaging", "send_text") => Json(json!({
            "ok": true,
            "message_id": Uuid::now_v7().to_string(),
            "text": payload.get("text").or_else(|| payload.get("content")).and_then(Value::as_str).unwrap_or("")
        }))
        .into_response(),
        ("feishu.messaging", "send_file") => {
            Json(json!({ "ok": true, "message_id": Uuid::now_v7().to_string() })).into_response()
        }
        ("feishu.approval", "create_approval" | "create_instance") => {
            create_approval_instance(State(state), Json(payload))
                .await
                .into_response()
        }
        ("feishu.approval", "get_approval" | "get_instance") => {
            let code = payload
                .get("instance_code")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            get_approval_instance(State(state), Path(code)).await
        }
        ("feishu.oauth", "list_accounts") => list_accounts(State(state), headers).await,
        _ => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("未知飞书跨插件服务调用：{service_name}.{method}") })),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    #[test]
    fn builds_valid_feishu_card_v2() {
        let card = build_approval_card_v2(&ApprovalCardRequest {
            title: "生产发布审批".to_string(),
            subtitle: "核心服务发布".to_string(),
            markdown_body: "**镜像**：v2.4.0".to_string(),
            callback_token: "cb_tok_001".to_string(),
            template_color: "blue".to_string(),
        })
        .unwrap();
        assert_eq!(card["schema"], json!("2.0"));
        assert_eq!(api_base_for_domain("lark"), "https://open.larksuite.com");
        assert_eq!(
            build_user_avatar_url(17, "avatars/user_17_95fb03d9dc10.webp"),
            "/api/auth/users/17/avatar/?v=95fb03d9dc10"
        );
    }

    #[tokio::test]
    async fn handles_card_challenge_approvals_and_oauth_urls_from_host_config() {
        let mock_host = Router::new().route(
            "/_internal/host/plugins/feishu/config",
            get(|| async {
                Json(json!({
                    "config": {
                        "domain": "feishu",
                        "app_id": "cli_test_app_id",
                        "redirect_uri": "http://wf.devops.gem.io/feishu-callback",
                        "oauth_scopes": "contact:user.base:readonly offline_access",
                        "login_enabled": true
                    },
                    "secrets": {
                        "app_secret": "decrypted-secret"
                    }
                }))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, mock_host).await;
        });

        let state = Arc::new(LarkPluginState::with_pg(
            None,
            format!("http://{addr}"),
            "test-secret".to_string(),
            None,
            String::new(),
        ));
        let service = build_service(state);

        let login_status_res = service
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/feishu/login-status/")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = axum::body::to_bytes(login_status_res.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "login_enabled": true, "domain": "feishu" })
        );

        let login_url_res = service
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/auth/feishu/login_url/")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = axum::body::to_bytes(login_url_res.into_body(), usize::MAX)
            .await
            .unwrap();
        let login_url_json: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            login_url_json["authorize_url"],
            json!("https://accounts.feishu.cn/open-apis/authen/v1/authorize?app_id=cli_test_app_id&redirect_uri=http%3A%2F%2Fwf.devops.gem.io%2Ffeishu-callback&scope=contact%3Auser.base%3Areadonly+offline_access")
        );

        let qr_res = service
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/auth/feishu/qr_login_url/")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = axum::body::to_bytes(qr_res.into_body(), usize::MAX)
            .await
            .unwrap();
        let qr_json: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            qr_json["goto_url"],
            json!("https://passport.feishu.cn/suite/passport/oauth/authorize?client_id=cli_test_app_id&redirect_uri=http%3A%2F%2Fwf.devops.gem.io%2Ffeishu-callback&response_type=code&state=")
        );
        assert_eq!(
            qr_json["redirect_url_with_code"],
            json!("https://passport.feishu.cn/suite/passport/oauth/authorize?client_id=cli_test_app_id&redirect_uri=http%3A%2F%2Fwf.devops.gem.io%2Ffeishu-callback&response_type=code&state=&tmp_code={tmp_code}")
        );

        let avatar_res = service
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/auth/feishu/avatar/")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = axum::body::to_bytes(avatar_res.into_body(), usize::MAX)
            .await
            .unwrap();
        let avatar_json: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(avatar_json["configured"], json!(true));
        assert_eq!(avatar_json["available"], json!(false));
        assert_eq!(avatar_json["reason"], json!("请先绑定飞书账号"));

        let challenge_res = service
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/feishu/card-callback/")
                    .header("content-type", "application/json")
                    .body(Body::from(json!({ "challenge": "abc-123" }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = axum::body::to_bytes(challenge_res.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap()["challenge"],
            json!("abc-123")
        );

        let create_res = service
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/feishu/approvals/instances/")
                    .header("content-type", "application/json")
                    .body(Body::from(json!({ "approval_code": "RELEASE_01" }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(create_res.status(), StatusCode::CREATED);
    }
}
