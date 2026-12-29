use std::collections::HashSet;

use serde_json::{Map, Value, json};
use sqlx::Row;
use url::Url;

use crate::LarkPluginState;

pub const PLUGIN_ID: &str = "feishu";
pub const GATEWAY_SERVICE_NAME: &str = "gateway";
pub const GATEWAY_DEFAULT_PORT: u16 = 8790;
pub const DOMAIN_FEISHU: &str = "feishu";
pub const DOMAIN_LARK: &str = "lark";
pub const DEFAULT_OAUTH_SCOPES: &str = "contact:user.base:readonly offline_access";
pub const CALLBACK_MODE_LONG_CONNECTION: &str = "long_connection";
pub const CALLBACK_MODE_HTTP: &str = "http";
pub const URGENT_MODE_NONE: &str = "none";
pub const URGENT_MODE_APP: &str = "app";
pub const URGENT_MODE_SMS: &str = "sms";
pub const URGENT_MODE_PHONE: &str = "phone";
pub const PROJECT_SCOPE_PREFIX: &str = "project:";

#[derive(Debug, Clone)]
pub struct FeishuEndpoints {
    pub ws_domain: String,
    pub open_base_url: String,
    pub authorize_url: String,
    pub qr_authorize_url: String,
    pub token_url: String,
    pub user_info_url: String,
    pub applink_host: String,
}

#[derive(Debug, Clone)]
pub struct FeishuCredentials {
    pub domain: String,
    pub app_id: String,
    pub app_secret: String,
    pub redirect_uri: String,
    pub oauth_scopes: String,
    pub site_url: String,
    pub login_enabled: bool,
    pub callback_mode: String,
    pub auto_match_email: bool,
    pub url_preview_enabled: bool,
    pub chatops_enabled: bool,
    pub verification_token: String,
    pub encrypt_key: String,
    pub source: String,
    pub project_id: Option<i64>,
    pub identity_scope: String,
    pub endpoints: FeishuEndpoints,
}

#[derive(Debug, Clone)]
pub struct FeishuProjectConfig {
    pub override_credentials: bool,
    pub domain: String,
    pub app_id: String,
    pub app_secret: String,
    pub redirect_uri: String,
    pub oauth_scopes: String,
    pub callback_mode: String,
    pub verification_token: String,
    pub encrypt_key: String,
    pub default_notify_enabled: bool,
    pub default_notify_open_ids: Vec<String>,
    pub default_notify_chat_ids: Vec<String>,
    pub default_urgent_mode: String,
    pub thread_aggregation_enabled: bool,
    pub webhook_enabled: bool,
    pub webhook_url: String,
    pub webhook_secret: String,
}

#[derive(Debug, Clone)]
pub struct ManagedServiceInfo {
    pub available: bool,
    pub service_name: String,
    pub status: String,
    pub runtime_driver: String,
    pub external_override_enabled: bool,
    pub endpoint_url: String,
    pub token: String,
}

impl ManagedServiceInfo {
    pub fn unavailable() -> Self {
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

    pub fn to_meta_json(&self) -> Value {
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

pub fn api_base_for_domain(domain: &str) -> &'static str {
    if domain.eq_ignore_ascii_case(DOMAIN_LARK) {
        "https://open.larksuite.com"
    } else {
        "https://open.feishu.cn"
    }
}

pub fn resolve_endpoints(domain: &str) -> FeishuEndpoints {
    resolve_endpoints_with_override(domain, None)
}

pub fn resolve_endpoints_with_override(
    domain: &str,
    open_api_base_override: Option<&str>,
) -> FeishuEndpoints {
    let mut endpoints = if domain.trim().eq_ignore_ascii_case(DOMAIN_LARK) {
        FeishuEndpoints {
            ws_domain: "https://open.larksuite.com".to_string(),
            open_base_url: "https://open.larksuite.com/open-apis".to_string(),
            authorize_url: "https://accounts.larksuite.com/open-apis/authen/v1/authorize"
                .to_string(),
            qr_authorize_url: "https://passport.larksuite.com/suite/passport/oauth/authorize"
                .to_string(),
            token_url: "https://open.larksuite.com/open-apis/authen/v2/oauth/token".to_string(),
            user_info_url: "https://open.larksuite.com/open-apis/authen/v1/user_info".to_string(),
            applink_host: "applink.larksuite.com".to_string(),
        }
    } else {
        FeishuEndpoints {
            ws_domain: "https://open.feishu.cn".to_string(),
            open_base_url: "https://open.feishu.cn/open-apis".to_string(),
            authorize_url: "https://accounts.feishu.cn/open-apis/authen/v1/authorize".to_string(),
            qr_authorize_url: "https://passport.feishu.cn/suite/passport/oauth/authorize"
                .to_string(),
            token_url: "https://open.feishu.cn/open-apis/authen/v2/oauth/token".to_string(),
            user_info_url: "https://open.feishu.cn/open-apis/authen/v1/user_info".to_string(),
            applink_host: "applink.feishu.cn".to_string(),
        }
    };
    if let Some(override_base) = open_api_base_override
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let trimmed = override_base.trim_end_matches('/');
        endpoints.open_base_url = format!("{trimmed}/open-apis");
        endpoints.token_url = format!("{trimmed}/open-apis/authen/v2/oauth/token");
        endpoints.user_info_url = format!("{trimmed}/open-apis/authen/v1/user_info");
    }
    endpoints
}

pub fn normalize_domain_checked(raw_domain: Option<&str>) -> Result<String, String> {
    let domain = raw_domain.unwrap_or(DOMAIN_FEISHU).trim().to_ascii_lowercase();
    if domain.is_empty() {
        return Ok(DOMAIN_FEISHU.to_string());
    }
    if domain != DOMAIN_FEISHU && domain != DOMAIN_LARK {
        return Err("domain 不合法，仅支持 feishu, lark。".to_string());
    }
    Ok(domain)
}

pub fn normalize_domain(raw_domain: Option<&str>) -> String {
    if raw_domain
        .unwrap_or(DOMAIN_FEISHU)
        .trim()
        .eq_ignore_ascii_case(DOMAIN_LARK)
    {
        DOMAIN_LARK.to_string()
    } else {
        DOMAIN_FEISHU.to_string()
    }
}

pub fn build_chat_applink(chat_id: &str, domain: &str) -> String {
    let trimmed = chat_id.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let host = resolve_endpoints(domain).applink_host;
    format!("https://{host}/client/chat/open?openChatId={trimmed}")
}

pub fn mask_secret(secret: &str) -> String {
    if secret.is_empty() {
        return String::new();
    }
    if secret.chars().count() > 6 {
        let prefix: String = secret.chars().take(6).collect();
        format!("{prefix}***")
    } else {
        "***".to_string()
    }
}

pub fn project_identity_scope(project_id: i64) -> String {
    format!("{PROJECT_SCOPE_PREFIX}{project_id}")
}

pub fn parse_project_id_from_scope(scope: &str) -> Option<i64> {
    scope
        .trim()
        .strip_prefix(PROJECT_SCOPE_PREFIX)
        .and_then(|value| value.parse::<i64>().ok())
}

pub fn parse_string_list(value: Option<&Value>) -> Vec<String> {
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

fn normalize_http_url(
    raw_value: Option<&Value>,
    field_name: &str,
    strip_trailing_slash: bool,
) -> Result<String, String> {
    let mut value = raw_value
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if strip_trailing_slash {
        value = value.trim_end_matches('/').to_string();
    }
    if !value.is_empty() && !value.starts_with("http://") && !value.starts_with("https://") {
        return Err(format!("{field_name} 必须以 http:// 或 https:// 开头。"));
    }
    Ok(value)
}

fn normalize_oauth_scopes(raw_value: Option<&Value>) -> String {
    match raw_value {
        None | Some(Value::Null) => DEFAULT_OAUTH_SCOPES.to_string(),
        Some(Value::String(text)) => text.split_whitespace().collect::<Vec<&str>>().join(" "),
        Some(other) => other
            .to_string()
            .split_whitespace()
            .collect::<Vec<&str>>()
            .join(" "),
    }
}

fn normalize_callback_mode(raw_value: Option<&Value>) -> Result<String, String> {
    let mode = raw_value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(CALLBACK_MODE_LONG_CONNECTION)
        .to_ascii_lowercase();
    if mode != CALLBACK_MODE_LONG_CONNECTION && mode != CALLBACK_MODE_HTTP {
        return Err("callback_mode 不合法，仅支持 http, long_connection。".to_string());
    }
    Ok(mode)
}

fn normalize_urgent_mode(raw_value: Option<&Value>) -> Result<String, String> {
    let mode = raw_value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(URGENT_MODE_NONE)
        .to_ascii_lowercase();
    if !matches!(
        mode.as_str(),
        URGENT_MODE_NONE | URGENT_MODE_APP | URGENT_MODE_SMS | URGENT_MODE_PHONE
    ) {
        return Err("default_urgent_mode 不合法，仅支持 app, none, phone, sms。".to_string());
    }
    Ok(mode)
}

pub fn default_global_config() -> Value {
    json!({
        "domain": DOMAIN_FEISHU,
        "app_id": "",
        "redirect_uri": "",
        "oauth_scopes": DEFAULT_OAUTH_SCOPES,
        "site_url": "",
        "login_enabled": false,
        "callback_mode": CALLBACK_MODE_LONG_CONNECTION,
        "auto_match_email": true,
        "url_preview_enabled": true,
        "chatops_enabled": true
    })
}

pub fn normalize_global_config(raw_config: &Value) -> Result<Value, String> {
    if raw_config.is_null() || raw_config.as_str() == Some("") {
        return Ok(default_global_config());
    }
    let Some(object) = raw_config.as_object() else {
        return Err("飞书通用配置必须是 JSON 对象。".to_string());
    };
    Ok(json!({
        "domain": normalize_domain_checked(object.get("domain").and_then(Value::as_str))?,
        "app_id": object.get("app_id").and_then(Value::as_str).unwrap_or("").trim(),
        "redirect_uri": normalize_http_url(object.get("redirect_uri"), "redirect_uri", false)?,
        "oauth_scopes": normalize_oauth_scopes(object.get("oauth_scopes")),
        "site_url": normalize_http_url(object.get("site_url"), "site_url", true)?,
        "login_enabled": object.get("login_enabled").and_then(Value::as_bool).unwrap_or(false),
        "callback_mode": normalize_callback_mode(object.get("callback_mode"))?,
        "auto_match_email": object.get("auto_match_email").and_then(Value::as_bool).unwrap_or(true),
        "url_preview_enabled": object.get("url_preview_enabled").and_then(Value::as_bool).unwrap_or(true),
        "chatops_enabled": object.get("chatops_enabled").and_then(Value::as_bool).unwrap_or(true)
    }))
}

pub fn default_project_config() -> Value {
    json!({
        "override_credentials": false,
        "domain": DOMAIN_FEISHU,
        "app_id": "",
        "redirect_uri": "",
        "oauth_scopes": DEFAULT_OAUTH_SCOPES,
        "callback_mode": CALLBACK_MODE_LONG_CONNECTION,
        "default_notify_enabled": false,
        "default_notify_open_ids": [],
        "default_notify_chat_ids": [],
        "default_urgent_mode": URGENT_MODE_NONE,
        "thread_aggregation_enabled": true,
        "webhook_enabled": false,
        "webhook_url": ""
    })
}

pub fn normalize_project_config(raw_config: &Value) -> Result<Value, String> {
    if raw_config.is_null() || raw_config.as_str() == Some("") {
        return Ok(default_project_config());
    }
    let Some(object) = raw_config.as_object() else {
        return Err("飞书项目配置必须是 JSON 对象。".to_string());
    };
    Ok(json!({
        "override_credentials": object.get("override_credentials").and_then(Value::as_bool).unwrap_or(false),
        "domain": normalize_domain_checked(object.get("domain").and_then(Value::as_str))?,
        "app_id": object.get("app_id").and_then(Value::as_str).unwrap_or("").trim(),
        "redirect_uri": normalize_http_url(object.get("redirect_uri"), "redirect_uri", false)?,
        "oauth_scopes": normalize_oauth_scopes(object.get("oauth_scopes")),
        "callback_mode": normalize_callback_mode(object.get("callback_mode"))?,
        "default_notify_enabled": object.get("default_notify_enabled").and_then(Value::as_bool).unwrap_or(false),
        "default_notify_open_ids": parse_string_list(object.get("default_notify_open_ids")),
        "default_notify_chat_ids": parse_string_list(object.get("default_notify_chat_ids")),
        "default_urgent_mode": normalize_urgent_mode(object.get("default_urgent_mode"))?,
        "thread_aggregation_enabled": object.get("thread_aggregation_enabled").and_then(Value::as_bool).unwrap_or(true),
        "webhook_enabled": object.get("webhook_enabled").and_then(Value::as_bool).unwrap_or(false),
        "webhook_url": normalize_http_url(object.get("webhook_url"), "webhook_url", false)?
    }))
}

pub async fn encrypt_via_host(
    http_client: &reqwest::Client,
    host_url: &str,
    plaintext: &str,
) -> Result<String, String> {
    let trimmed = plaintext.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let url = format!("{}/_internal/host/crypto/encrypt", host_url.trim_end_matches('/'));
    let response = http_client
        .post(&url)
        .json(&json!({ "plaintext": trimmed }))
        .send()
        .await
        .map_err(|error| format!("调用宿主加密服务失败：{error}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "宿主加密服务返回异常状态（HTTP {}），已拒绝明文存储。",
            response.status().as_u16()
        ));
    }
    let parsed: Value = response
        .json()
        .await
        .map_err(|error| format!("解析宿主加密服务响应失败：{error}"))?;
    let ciphertext = parsed
        .get("ciphertext")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "宿主加密服务未返回有效密文，已拒绝明文存储。".to_string())?;
    Ok(ciphertext.to_string())
}

pub async fn decrypt_via_host(
    http_client: &reqwest::Client,
    host_url: &str,
    ciphertext: &str,
) -> Result<String, String> {
    let trimmed = ciphertext.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let url = format!("{}/_internal/host/crypto/decrypt", host_url.trim_end_matches('/'));
    let response = http_client
        .post(&url)
        .json(&json!({ "ciphertext": trimmed }))
        .send()
        .await
        .map_err(|error| format!("调用宿主解密服务失败：{error}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "宿主解密服务返回异常状态（HTTP {}）。",
            response.status().as_u16()
        ));
    }
    let parsed: Value = response
        .json()
        .await
        .map_err(|error| format!("解析宿主解密服务响应失败：{error}"))?;
    let plaintext = parsed
        .get("plaintext")
        .and_then(Value::as_str)
        .ok_or_else(|| "宿主解密服务未返回有效明文。".to_string())?;
    Ok(plaintext.trim().to_string())
}

async fn resolve_secret_from_map(
    http_client: &reqwest::Client,
    host_url: &str,
    secrets: &Value,
    encrypted_key: &str,
    plain_key: &str,
) -> Result<String, String> {
    if let Some(encrypted) = secrets
        .get(encrypted_key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return decrypt_via_host(http_client, host_url, encrypted).await;
    }
    if let Some(plain) = secrets
        .get(plain_key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return Ok(plain.to_string());
    }
    Ok(String::new())
}

struct SecretFieldSpec<'a> {
    plain_key: &'a str,
    encrypted_key: &'a str,
    clear_key: &'a str,
    keep_key: &'a str,
}

async fn apply_secret_update(
    http_client: &reqwest::Client,
    host_url: &str,
    incoming_object: &Map<String, Value>,
    next_secrets: &mut Map<String, Value>,
    spec: &SecretFieldSpec<'_>,
) -> Result<(), String> {
    if incoming_object
        .get(spec.clear_key)
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        next_secrets.remove(spec.encrypted_key);
        return Ok(());
    }
    let Some(raw_value) = incoming_object.get(spec.plain_key) else {
        return Ok(());
    };
    let incoming = raw_value.as_str().unwrap_or("").trim();
    if !incoming.is_empty() && !incoming.ends_with("***") {
        let encrypted = encrypt_via_host(http_client, host_url, incoming).await?;
        next_secrets.insert(spec.encrypted_key.to_string(), Value::String(encrypted));
    } else if incoming.is_empty()
        && !incoming_object
            .get(spec.keep_key)
            .and_then(Value::as_bool)
            .unwrap_or(true)
    {
        next_secrets.remove(spec.encrypted_key);
    }
    Ok(())
}

pub async fn serialize_global_config_with_secrets(
    state: &LarkPluginState,
    raw_config: &Value,
    raw_secrets: &Value,
) -> Result<Value, String> {
    let normalized = normalize_global_config(raw_config)?;
    let app_secret = resolve_secret_from_map(
        &state.http_client,
        &state.host_url,
        raw_secrets,
        "app_secret_encrypted",
        "app_secret",
    )
    .await?;
    let verification_token = resolve_secret_from_map(
        &state.http_client,
        &state.host_url,
        raw_secrets,
        "verification_token_encrypted",
        "verification_token",
    )
    .await?;
    let encrypt_key = resolve_secret_from_map(
        &state.http_client,
        &state.host_url,
        raw_secrets,
        "encrypt_key_encrypted",
        "encrypt_key",
    )
    .await?;
    let mut output = normalized.as_object().cloned().unwrap_or_default();
    output.insert("app_secret".to_string(), json!(mask_secret(&app_secret)));
    output.insert("has_app_secret".to_string(), json!(!app_secret.is_empty()));
    output.insert(
        "verification_token".to_string(),
        json!(mask_secret(&verification_token)),
    );
    output.insert(
        "has_verification_token".to_string(),
        json!(!verification_token.is_empty()),
    );
    output.insert("encrypt_key".to_string(), json!(mask_secret(&encrypt_key)));
    output.insert(
        "has_encrypt_key".to_string(),
        json!(!encrypt_key.is_empty()),
    );
    Ok(Value::Object(output))
}

pub async fn validate_and_split_global_config(
    state: &LarkPluginState,
    raw_config: &Value,
    existing_config: &Value,
    existing_secrets: &Value,
) -> Result<(Value, Value), String> {
    let Some(incoming_object) = raw_config.as_object() else {
        return Err("飞书通用配置必须是 JSON 对象。".to_string());
    };
    let mut merged = normalize_global_config(existing_config)?
        .as_object()
        .cloned()
        .unwrap_or_default();
    for (key, value) in incoming_object {
        merged.insert(key.clone(), value.clone());
    }
    let normalized_config = normalize_global_config(&Value::Object(merged))?;
    let mut next_secrets = existing_secrets.as_object().cloned().unwrap_or_default();
    let specs = [
        SecretFieldSpec {
            plain_key: "app_secret",
            encrypted_key: "app_secret_encrypted",
            clear_key: "clear_app_secret",
            keep_key: "keep_existing_secret",
        },
        SecretFieldSpec {
            plain_key: "verification_token",
            encrypted_key: "verification_token_encrypted",
            clear_key: "clear_verification_token",
            keep_key: "keep_existing_verification_token",
        },
        SecretFieldSpec {
            plain_key: "encrypt_key",
            encrypted_key: "encrypt_key_encrypted",
            clear_key: "clear_encrypt_key",
            keep_key: "keep_existing_encrypt_key",
        },
    ];
    for spec in &specs {
        apply_secret_update(
            &state.http_client,
            &state.host_url,
            incoming_object,
            &mut next_secrets,
            spec,
        )
        .await?;
    }
    Ok((normalized_config, Value::Object(next_secrets)))
}

pub async fn serialize_project_config_with_secrets(
    state: &LarkPluginState,
    raw_config: &Value,
    raw_secrets: &Value,
) -> Result<Value, String> {
    let normalized = normalize_project_config(raw_config)?;
    let app_secret = resolve_secret_from_map(
        &state.http_client,
        &state.host_url,
        raw_secrets,
        "app_secret_encrypted",
        "app_secret",
    )
    .await?;
    let verification_token = resolve_secret_from_map(
        &state.http_client,
        &state.host_url,
        raw_secrets,
        "verification_token_encrypted",
        "verification_token",
    )
    .await?;
    let encrypt_key = resolve_secret_from_map(
        &state.http_client,
        &state.host_url,
        raw_secrets,
        "encrypt_key_encrypted",
        "encrypt_key",
    )
    .await?;
    let webhook_secret = resolve_secret_from_map(
        &state.http_client,
        &state.host_url,
        raw_secrets,
        "webhook_secret_encrypted",
        "webhook_secret",
    )
    .await?;
    let mut output = normalized.as_object().cloned().unwrap_or_default();
    output.insert("app_secret".to_string(), json!(mask_secret(&app_secret)));
    output.insert("has_app_secret".to_string(), json!(!app_secret.is_empty()));
    output.insert(
        "verification_token".to_string(),
        json!(mask_secret(&verification_token)),
    );
    output.insert(
        "has_verification_token".to_string(),
        json!(!verification_token.is_empty()),
    );
    output.insert("encrypt_key".to_string(), json!(mask_secret(&encrypt_key)));
    output.insert(
        "has_encrypt_key".to_string(),
        json!(!encrypt_key.is_empty()),
    );
    output.insert(
        "webhook_secret".to_string(),
        json!(mask_secret(&webhook_secret)),
    );
    output.insert(
        "has_webhook_secret".to_string(),
        json!(!webhook_secret.is_empty()),
    );
    Ok(Value::Object(output))
}

pub async fn validate_and_split_project_config(
    state: &LarkPluginState,
    raw_config: &Value,
    existing_config: &Value,
    existing_secrets: &Value,
) -> Result<(Value, Value), String> {
    let Some(incoming_object) = raw_config.as_object() else {
        return Err("飞书项目配置必须是 JSON 对象。".to_string());
    };
    let mut merged = normalize_project_config(existing_config)?
        .as_object()
        .cloned()
        .unwrap_or_default();
    for (key, value) in incoming_object {
        merged.insert(key.clone(), value.clone());
    }
    let normalized_config = normalize_project_config(&Value::Object(merged))?;
    let mut next_secrets = existing_secrets.as_object().cloned().unwrap_or_default();
    let specs = [
        SecretFieldSpec {
            plain_key: "app_secret",
            encrypted_key: "app_secret_encrypted",
            clear_key: "clear_app_secret",
            keep_key: "keep_existing_secret",
        },
        SecretFieldSpec {
            plain_key: "verification_token",
            encrypted_key: "verification_token_encrypted",
            clear_key: "clear_verification_token",
            keep_key: "keep_existing_verification_token",
        },
        SecretFieldSpec {
            plain_key: "encrypt_key",
            encrypted_key: "encrypt_key_encrypted",
            clear_key: "clear_encrypt_key",
            keep_key: "keep_existing_encrypt_key",
        },
        SecretFieldSpec {
            plain_key: "webhook_secret",
            encrypted_key: "webhook_secret_encrypted",
            clear_key: "clear_webhook_secret",
            keep_key: "keep_existing_webhook_secret",
        },
    ];
    for spec in &specs {
        apply_secret_update(
            &state.http_client,
            &state.host_url,
            incoming_object,
            &mut next_secrets,
            spec,
        )
        .await?;
    }
    Ok((normalized_config, Value::Object(next_secrets)))
}

pub fn parse_global_credentials(
    config: &Value,
    secrets: &Value,
    open_api_base_override: Option<&str>,
) -> FeishuCredentials {
    let domain = normalize_domain(config.get("domain").and_then(Value::as_str));
    let endpoints = resolve_endpoints_with_override(&domain, open_api_base_override);
    FeishuCredentials {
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
        oauth_scopes: normalize_oauth_scopes(config.get("oauth_scopes")),
        site_url: config
            .get("site_url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .trim_end_matches('/')
            .to_string(),
        login_enabled: config
            .get("login_enabled")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        callback_mode: config
            .get("callback_mode")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(CALLBACK_MODE_LONG_CONNECTION)
            .to_ascii_lowercase(),
        auto_match_email: config
            .get("auto_match_email")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        url_preview_enabled: config
            .get("url_preview_enabled")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        chatops_enabled: config
            .get("chatops_enabled")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        verification_token: secrets
            .get("verification_token")
            .or_else(|| secrets.get("verification_token_encrypted"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
        encrypt_key: secrets
            .get("encrypt_key")
            .or_else(|| secrets.get("encrypt_key_encrypted"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
        source: "global".to_string(),
        project_id: None,
        identity_scope: String::new(),
        endpoints,
    }
}

pub fn parse_project_config(config: &Value, secrets: &Value) -> FeishuProjectConfig {
    let domain = normalize_domain(config.get("domain").and_then(Value::as_str));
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
        oauth_scopes: normalize_oauth_scopes(config.get("oauth_scopes")),
        callback_mode: config
            .get("callback_mode")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(CALLBACK_MODE_LONG_CONNECTION)
            .to_ascii_lowercase(),
        verification_token: secrets
            .get("verification_token")
            .or_else(|| secrets.get("verification_token_encrypted"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
        encrypt_key: secrets
            .get("encrypt_key")
            .or_else(|| secrets.get("encrypt_key_encrypted"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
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
            .unwrap_or(URGENT_MODE_NONE)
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

async fn decrypt_db_secret_fields(state: &LarkPluginState, secrets: &mut Value) {
    for (encrypted_key, plain_key) in [
        ("app_secret_encrypted", "app_secret"),
        ("verification_token_encrypted", "verification_token"),
        ("encrypt_key_encrypted", "encrypt_key"),
        ("webhook_secret_encrypted", "webhook_secret"),
    ] {
        let encrypted = secrets
            .get(encrypted_key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        if let Some(ciphertext) = encrypted {
            if let Ok(plain) = decrypt_via_host(&state.http_client, &state.host_url, &ciphertext).await {
                if let Some(object) = secrets.as_object_mut() {
                    object.insert(plain_key.to_string(), Value::String(plain));
                }
            }
        }
    }
}

pub async fn load_global_credentials(state: &LarkPluginState) -> FeishuCredentials {
    let host_config_url = format!("{}/_internal/host/plugins/{PLUGIN_ID}/config", state.host_url);
    if let Ok(response) = state.http_client.get(&host_config_url).send().await {
        if response.status().is_success() {
            if let Ok(parsed) = response.json::<Value>().await {
                let config = parsed.get("config").cloned().unwrap_or_else(|| json!({}));
                let secrets = parsed.get("secrets").cloned().unwrap_or_else(|| json!({}));
                let has_data = config.as_object().is_some_and(|map| !map.is_empty())
                    || secrets.as_object().is_some_and(|map| !map.is_empty());
                if has_data {
                    return parse_global_credentials(
                        &config,
                        &secrets,
                        state.open_api_base_override.as_deref(),
                    );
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
            decrypt_db_secret_fields(state, &mut secrets).await;
            return parse_global_credentials(
                &config,
                &secrets,
                state.open_api_base_override.as_deref(),
            );
        }
    }

    parse_global_credentials(
        &json!({}),
        &json!({}),
        state.open_api_base_override.as_deref(),
    )
}

pub async fn load_project_config(state: &LarkPluginState, project_id: i64) -> FeishuProjectConfig {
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
            decrypt_db_secret_fields(state, &mut secrets).await;
            return parse_project_config(&config, &secrets);
        }
    }

    parse_project_config(&json!({}), &json!({}))
}

pub async fn resolve_effective_credentials(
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
    let endpoints = resolve_endpoints_with_override(
        &project_config.domain,
        state.open_api_base_override.as_deref(),
    );
    FeishuCredentials {
        domain: project_config.domain,
        app_id: project_config.app_id,
        app_secret: project_config.app_secret,
        redirect_uri,
        oauth_scopes: project_config.oauth_scopes,
        site_url: global.site_url,
        login_enabled: global.login_enabled,
        callback_mode: project_config.callback_mode,
        auto_match_email: global.auto_match_email,
        url_preview_enabled: global.url_preview_enabled,
        chatops_enabled: global.chatops_enabled,
        verification_token: project_config.verification_token,
        encrypt_key: project_config.encrypt_key,
        source: "project".to_string(),
        project_id: Some(project_id),
        identity_scope: if uses_distinct_app {
            project_identity_scope(project_id)
        } else {
            String::new()
        },
        endpoints,
    }
}

pub fn is_effective_oauth_configured(credentials: &FeishuCredentials) -> bool {
    !credentials.app_id.is_empty()
        && !credentials.app_secret.is_empty()
        && !credentials.redirect_uri.is_empty()
}

pub async fn resolve_effective_site_url(
    state: &LarkPluginState,
    credentials: &FeishuCredentials,
) -> String {
    let configured = credentials.site_url.trim().trim_end_matches('/');
    if !configured.is_empty() {
        return configured.to_string();
    }
    if let Some(pool) = &state.pool {
        if let Ok(Some(site_url)) = sqlx::query_scalar::<_, String>(
            "SELECT COALESCE(data->>'site_url', '') FROM public.platform_config_platformconfig ORDER BY id ASC LIMIT 1",
        )
        .fetch_optional(pool)
        .await
        {
            let trimmed = site_url.trim().trim_end_matches('/');
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    let redirect = credentials.redirect_uri.trim();
    if !redirect.is_empty() {
        if let Ok(parsed) = Url::parse(redirect) {
            if matches!(parsed.scheme(), "http" | "https") {
                if let Some(host) = parsed.host_str() {
                    return match parsed.port() {
                        Some(port) => format!("{}://{host}:{port}", parsed.scheme()),
                        None => format!("{}://{host}", parsed.scheme()),
                    };
                }
            }
        }
    }
    String::new()
}

pub async fn list_all_configured_apps(state: &LarkPluginState) -> Vec<FeishuCredentials> {
    let mut apps = Vec::new();
    let global = load_global_credentials(state).await;
    if !global.app_id.is_empty() && !global.app_secret.is_empty() {
        apps.push(global.clone());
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
        for project_id in project_ids {
            let project_config = load_project_config(state, project_id).await;
            if !project_config.override_credentials
                || project_config.app_id.is_empty()
                || project_config.app_secret.is_empty()
            {
                continue;
            }
            let uses_distinct_app = project_config.app_id != global.app_id;
            let redirect_uri = if !project_config.redirect_uri.is_empty() {
                project_config.redirect_uri
            } else {
                global.redirect_uri.clone()
            };
            let endpoints = resolve_endpoints_with_override(
                &project_config.domain,
                state.open_api_base_override.as_deref(),
            );
            apps.push(FeishuCredentials {
                domain: project_config.domain,
                app_id: project_config.app_id,
                app_secret: project_config.app_secret,
                redirect_uri,
                oauth_scopes: project_config.oauth_scopes,
                site_url: global.site_url.clone(),
                login_enabled: global.login_enabled,
                callback_mode: project_config.callback_mode,
                auto_match_email: global.auto_match_email,
                url_preview_enabled: global.url_preview_enabled,
                chatops_enabled: global.chatops_enabled,
                verification_token: project_config.verification_token,
                encrypt_key: project_config.encrypt_key,
                source: "project".to_string(),
                project_id: Some(project_id),
                identity_scope: if uses_distinct_app {
                    project_identity_scope(project_id)
                } else {
                    String::new()
                },
                endpoints,
            });
        }
    }
    apps
}

pub async fn list_long_connection_app_targets(state: &LarkPluginState) -> Vec<FeishuCredentials> {
    let mut targets = Vec::new();
    let mut seen_app_ids = HashSet::new();
    for app_config in list_all_configured_apps(state).await {
        if app_config.callback_mode != CALLBACK_MODE_LONG_CONNECTION {
            continue;
        }
        if seen_app_ids.insert(app_config.app_id.clone()) {
            targets.push(app_config);
        }
    }
    targets
}

pub async fn load_gateway_service(state: &LarkPluginState) -> ManagedServiceInfo {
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
            let token = decrypt_via_host(&state.http_client, &state.host_url, &raw_token)
                .await
                .unwrap_or_else(|_| raw_token.trim().to_string());
            return ManagedServiceInfo {
                available: !endpoint_url.is_empty(),
                service_name: record
                    .try_get::<String, _>("service_name")
                    .unwrap_or_else(|_| GATEWAY_SERVICE_NAME.to_string()),
                status: record
                    .try_get::<String, _>("status")
                    .unwrap_or_else(|_| "PENDING".to_string()),
                runtime_driver: record
                    .try_get::<String, _>("runtime_driver")
                    .unwrap_or_default(),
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
                let raw_token = parsed
                    .get("auth_token")
                    .or_else(|| parsed.get("token"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let token = decrypt_via_host(&state.http_client, &state.host_url, raw_token)
                    .await
                    .unwrap_or_else(|_| raw_token.trim().to_string());
                if !endpoint_url.is_empty() || !token.is_empty() {
                    return ManagedServiceInfo {
                        available: !endpoint_url.is_empty(),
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

pub async fn build_gateway_apps_payload(state: &LarkPluginState) -> Value {
    let targets = list_long_connection_app_targets(state).await;
    let global = load_global_credentials(state).await;
    let idle_reason = if targets.is_empty() {
        if global.callback_mode != CALLBACK_MODE_LONG_CONNECTION {
            "当前使用 HTTP 回调模式"
        } else {
            "未配置飞书 App ID 或 App Secret"
        }
    } else {
        ""
    };
    let apps: Vec<Value> = targets
        .into_iter()
        .map(|item| {
            json!({
                "app_id": item.app_id,
                "app_secret": item.app_secret,
                "domain": item.domain,
                "ws_domain": item.endpoints.ws_domain,
                "source": item.source,
                "project_id": item.project_id
            })
        })
        .collect();
    json!({
        "config_version": state.get_config_version(),
        "primary_app_id": global.app_id,
        "idle_reason": idle_reason,
        "apps": apps
    })
}

pub async fn push_apps_to_gateway(state: &LarkPluginState) -> Value {
    let gateway = load_gateway_service(state).await;
    if !gateway.available || gateway.endpoint_url.is_empty() {
        return json!({ "synced": 0, "skipped": true });
    }
    let payload = build_gateway_apps_payload(state).await;
    let mut request = state
        .http_client
        .put(format!("{}/internal/apps", gateway.endpoint_url))
        .header("Content-Type", "application/json; charset=utf-8")
        .timeout(std::time::Duration::from_secs(3));
    if !gateway.token.is_empty() {
        request = request.header("Authorization", format!("Bearer {}", gateway.token));
    }
    match request.json(&payload).send().await {
        Ok(response) if response.status().is_success() => response
            .json::<Value>()
            .await
            .unwrap_or_else(|_| json!({ "synced": 0 })),
        Ok(response) => json!({
            "synced": 0,
            "error": format!("HTTP {}", response.status().as_u16())
        }),
        Err(error) => json!({
            "synced": 0,
            "error": error.to_string()
        }),
    }
}
