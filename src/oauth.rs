use axum::http::StatusCode;
use chrono::{DateTime, Duration, Utc};
use serde_json::{Map, Value, json};
use sqlx::{PgPool, Row};

use crate::LarkPluginState;
use crate::config::{
    FeishuCredentials, PLUGIN_ID, decrypt_via_host, encrypt_via_host, load_global_credentials,
    parse_project_id_from_scope, resolve_effective_credentials,
};
use crate::feishu_api::{
    extract_avatar_url_from_value, fetch_feishu_user_profile, resolve_open_ids_by_emails,
};

const REFRESH_THRESHOLD_SECONDS: i64 = 300;
pub const UNCONFIGURED_OAUTH_MESSAGE: &str =
    "当前尚未配置飞书应用 OAuth 凭证，请联系管理员在飞书插件配置页完成设置。";
pub const UNBOUND_ACCOUNT_MESSAGE: &str =
    "当前工作流需要飞书账号授权，请先在个人设置绑定对应的飞书账号。";

#[derive(Debug, Clone)]
pub struct IdentityRow {
    pub scope: String,
    pub external_id: String,
    pub union_id: String,
    pub display_name: String,
    pub avatar_url: String,
    pub extra: Value,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct PlatformUserSummary {
    pub id: i64,
    pub username: String,
    pub first_name: String,
    pub email: String,
    pub platform_role: String,
    pub is_superuser: bool,
}

impl PlatformUserSummary {
    pub fn display_name(&self) -> String {
        if !self.first_name.trim().is_empty() {
            self.first_name.trim().to_string()
        } else {
            self.username.trim().to_string()
        }
    }
}

#[derive(Debug, Clone)]
pub struct FeishuUserCredentials {
    pub open_id: String,
    pub union_id: String,
    pub name: String,
    pub access_token: String,
    pub token_type: String,
    pub scope: String,
    pub expires_at: Option<DateTime<Utc>>,
    pub domain: String,
    pub open_base_url: String,
}

pub fn extract_oauth_avatar_url(user_info: &Value) -> String {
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

pub async fn post_oauth_token(
    state: &LarkPluginState,
    credentials: &FeishuCredentials,
    payload: &Value,
) -> Result<Value, String> {
    if credentials.app_id.is_empty() || credentials.app_secret.is_empty() {
        return Err("飞书应用凭证未配置。".to_string());
    }
    let response = state
        .http_client
        .post(&credentials.endpoints.token_url)
        .json(payload)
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

pub async fn exchange_oauth_code(
    state: &LarkPluginState,
    credentials: &FeishuCredentials,
    code: &str,
) -> Result<Value, String> {
    post_oauth_token(
        state,
        credentials,
        &json!({
            "grant_type": "authorization_code",
            "client_id": credentials.app_id,
            "client_secret": credentials.app_secret,
            "code": code,
            "redirect_uri": credentials.redirect_uri
        }),
    )
    .await
}

pub async fn refresh_oauth_access_token(
    state: &LarkPluginState,
    credentials: &FeishuCredentials,
    refresh_token: &str,
) -> Result<Value, String> {
    let trimmed = refresh_token.trim();
    if trimmed.is_empty() {
        return Err("缺少飞书 Refresh Token，请重新授权绑定。".to_string());
    }
    post_oauth_token(
        state,
        credentials,
        &json!({
            "grant_type": "refresh_token",
            "client_id": credentials.app_id,
            "client_secret": credentials.app_secret,
            "refresh_token": trimmed
        }),
    )
    .await
}

pub async fn fetch_oauth_user_info(
    state: &LarkPluginState,
    credentials: &FeishuCredentials,
    access_token: &str,
) -> Result<Value, String> {
    let response = state
        .http_client
        .get(&credentials.endpoints.user_info_url)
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

pub async fn build_token_extra(
    state: &LarkPluginState,
    token_data: &Value,
    existing_extra: Option<&Value>,
    credentials: &FeishuCredentials,
) -> Result<Value, String> {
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
        let encrypted = encrypt_via_host(&state.http_client, &state.host_url, access_token).await?;
        map.insert("access_token_encrypted".to_string(), json!(encrypted));
    }
    if let Some(refresh_token) = token_data
        .get("refresh_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let encrypted =
            encrypt_via_host(&state.http_client, &state.host_url, refresh_token).await?;
        map.insert("refresh_token_encrypted".to_string(), json!(encrypted));
    }
    let token_type = token_data
        .get("token_type")
        .and_then(Value::as_str)
        .or_else(|| map.get("token_type").and_then(Value::as_str))
        .unwrap_or("Bearer")
        .to_string();
    let scope = token_data
        .get("scope")
        .and_then(Value::as_str)
        .or_else(|| map.get("scope").and_then(Value::as_str))
        .unwrap_or(&credentials.oauth_scopes)
        .to_string();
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
    Ok(Value::Object(map))
}

pub async fn load_user_identity(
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

pub async fn find_any_user_identity(
    state: &LarkPluginState,
    pool: &PgPool,
    user_id: i64,
) -> (Option<IdentityRow>, FeishuCredentials) {
    let global_credentials = load_global_credentials(state).await;
    if let Some(identity) = load_user_identity(pool, user_id, "").await {
        return (Some(identity), global_credentials);
    }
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
        let credentials = match parse_project_id_from_scope(&scope) {
            Some(project_id) => resolve_effective_credentials(state, Some(project_id)).await,
            None => global_credentials,
        };
        return (
            Some(IdentityRow {
                scope,
                external_id: row.try_get("external_id").unwrap_or_default(),
                union_id: row.try_get("union_id").unwrap_or_default(),
                display_name: row.try_get("display_name").unwrap_or_default(),
                avatar_url: row.try_get("avatar_url").unwrap_or_default(),
                extra: row.try_get("extra").unwrap_or_else(|_| json!({})),
                updated_at: row
                    .try_get::<DateTime<Utc>, _>("updated_at")
                    .unwrap_or_else(|_| Utc::now()),
            }),
            credentials,
        );
    }
    (None, global_credentials)
}

pub fn serialize_feishu_binding(
    identity: Option<&IdentityRow>,
    project: Option<(i64, &str)>,
    configured: bool,
    domain: &str,
    app_id: &str,
) -> Value {
    let mut map = Map::new();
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
        json!(
            record
                .extra
                .get("scope")
                .and_then(Value::as_str)
                .unwrap_or("")
        ),
    );
    map.insert("expires_at".to_string(), expires_at);
    map.insert("has_refresh_token".to_string(), json!(has_refresh));
    map.insert(
        "updated_at".to_string(),
        json!(record.updated_at.to_rfc3339()),
    );
    Value::Object(map)
}

fn parse_iso_datetime(value: Option<&Value>) -> Option<DateTime<Utc>> {
    let text = value?.as_str()?.trim();
    if text.is_empty() {
        return None;
    }
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|timestamp| timestamp.with_timezone(&Utc))
}

pub async fn get_feishu_user_credentials(
    state: &LarkPluginState,
    user_id: i64,
    project_id: Option<i64>,
) -> Result<FeishuUserCredentials, (StatusCode, String)> {
    let credentials = resolve_effective_credentials(state, project_id).await;
    let identity = if let Some(pool) = &state.pool {
        load_user_identity(pool, user_id, &credentials.identity_scope).await
    } else {
        state
            .bindings
            .get(&format!("{user_id}:{}", credentials.identity_scope))
            .or_else(|| state.bindings.get(&user_id.to_string()))
            .map(|entry| {
                let record = entry.value();
                IdentityRow {
                    scope: credentials.identity_scope.clone(),
                    external_id: record
                        .get("open_id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    union_id: record
                        .get("union_id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    display_name: record
                        .get("feishu_name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    avatar_url: record
                        .get("feishu_avatar_url")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    extra: record.get("extra").cloned().unwrap_or_else(|| json!({})),
                    updated_at: Utc::now(),
                }
            })
            .filter(|row| !row.external_id.is_empty())
    };

    let Some(identity) = identity else {
        return Err((
            StatusCode::NOT_FOUND,
            "当前用户尚未绑定飞书账号。".to_string(),
        ));
    };

    let mut extra = identity.extra.clone();
    let encrypted_access = extra
        .get("access_token_encrypted")
        .and_then(Value::as_str)
        .unwrap_or("");
    let encrypted_refresh = extra
        .get("refresh_token_encrypted")
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut access_token = if !encrypted_access.is_empty() {
        decrypt_via_host(&state.http_client, &state.host_url, encrypted_access)
            .await
            .unwrap_or_default()
    } else {
        extra
            .get("access_token")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    };
    let refresh_token = if !encrypted_refresh.is_empty() {
        decrypt_via_host(&state.http_client, &state.host_url, encrypted_refresh)
            .await
            .unwrap_or_default()
    } else {
        extra
            .get("refresh_token")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    };
    let mut expires_at = parse_iso_datetime(extra.get("expires_at"));

    let should_refresh = !refresh_token.is_empty()
        && (access_token.is_empty()
            || expires_at.is_some_and(|expiry| {
                expiry <= Utc::now() + Duration::seconds(REFRESH_THRESHOLD_SECONDS)
            }));

    if should_refresh {
        let token_data = refresh_oauth_access_token(state, &credentials, &refresh_token)
            .await
            .map_err(|error| (StatusCode::BAD_REQUEST, error))?;
        let new_access = token_data
            .get("access_token")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if new_access.is_empty() {
            return Err((
                StatusCode::BAD_REQUEST,
                "飞书刷新令牌响应缺少 access_token。".to_string(),
            ));
        }
        let mut updated_extra =
            build_token_extra(state, &token_data, Some(&extra), &credentials)
                .await
                .map_err(|error| (StatusCode::BAD_GATEWAY, error))?;
        if let Some(object) = updated_extra.as_object_mut() {
            object.insert("last_refreshed_at".to_string(), json!(Utc::now().to_rfc3339()));
        }
        if let Some(pool) = &state.pool {
            let _ = sqlx::query(
                "UPDATE public.users_externaluseridentity
                 SET extra = $4, updated_at = NOW()
                 WHERE user_id = $1 AND provider = $2 AND scope = $3",
            )
            .bind(user_id)
            .bind(PLUGIN_ID)
            .bind(&identity.scope)
            .bind(&updated_extra)
            .execute(pool)
            .await;
        } else if let Some(mut binding) = state
            .bindings
            .get_mut(&format!("{user_id}:{}", credentials.identity_scope))
            .or_else(|| state.bindings.get_mut(&user_id.to_string()))
        {
            if let Some(object) = binding.as_object_mut() {
                object.insert("extra".to_string(), updated_extra.clone());
            }
        }
        extra = updated_extra;
        access_token = new_access;
        expires_at = parse_iso_datetime(extra.get("expires_at"));
    }

    let domain = extra
        .get("domain")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(&credentials.domain)
        .to_string();
    let token_type = extra
        .get("token_type")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .unwrap_or("Bearer")
        .to_string();
    let scope = extra
        .get("scope")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    Ok(FeishuUserCredentials {
        open_id: identity.external_id,
        union_id: identity.union_id,
        name: identity.display_name,
        access_token,
        token_type,
        scope,
        expires_at,
        domain,
        open_base_url: credentials.endpoints.open_base_url,
    })
}

pub fn build_feishu_auth_environment_map(credentials: &FeishuUserCredentials) -> Value {
    let expires_at = credentials
        .expires_at
        .map(|timestamp| timestamp.to_rfc3339())
        .unwrap_or_default();
    json!({
        "AUTH_FEISHU_OPEN_ID": credentials.open_id,
        "AUTH_FEISHU_UNION_ID": credentials.union_id,
        "AUTH_FEISHU_NAME": credentials.name,
        "AUTH_FEISHU_ACCESS_TOKEN": credentials.access_token,
        "AUTH_FEISHU_TOKEN_TYPE": credentials.token_type,
        "AUTH_FEISHU_SCOPE": credentials.scope,
        "AUTH_FEISHU_EXPIRES_AT": expires_at,
        "AUTH_FEISHU_DOMAIN": credentials.domain,
        "FEISHU_BASE_URL": credentials.open_base_url
    })
}

pub async fn resolve_user_open_id(
    state: &LarkPluginState,
    user_id: i64,
    project_id: Option<i64>,
) -> String {
    let credentials = resolve_effective_credentials(state, project_id).await;
    if let Some(pool) = &state.pool {
        if let Some(identity) = load_user_identity(pool, user_id, &credentials.identity_scope).await
        {
            if !identity.external_id.trim().is_empty() {
                return identity.external_id.trim().to_string();
            }
        }
        if credentials.auto_match_email {
            let email: String = sqlx::query_scalar(
                "SELECT COALESCE(email, '') FROM public.users_user WHERE id = $1 LIMIT 1",
            )
            .bind(user_id)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten()
            .unwrap_or_default();
            let normalized = email.trim().to_ascii_lowercase();
            if !normalized.is_empty() {
                if let Some(open_id) =
                    resolve_open_ids_by_emails(state, &credentials, &[normalized.clone()])
                        .await
                        .remove(&normalized)
                {
                    return open_id;
                }
            }
        }
        return String::new();
    }

    state
        .bindings
        .get(&format!("{user_id}:{}", credentials.identity_scope))
        .or_else(|| state.bindings.get(&user_id.to_string()))
        .and_then(|entry| {
            entry
                .get("open_id")
                .and_then(Value::as_str)
                .map(|value| value.trim().to_string())
        })
        .unwrap_or_default()
}

pub async fn find_platform_user_by_open_id(
    pool: &PgPool,
    open_id: &str,
    scope: &str,
) -> Option<PlatformUserSummary> {
    let normalized = open_id.trim();
    if normalized.is_empty() {
        return None;
    }
    let query_with_scope = |target_scope: &str| {
        sqlx::query(
            "SELECT u.id::bigint AS id, u.username, COALESCE(u.first_name, '') AS first_name,
                    COALESCE(u.email, '') AS email, COALESCE(u.platform_role, 'REPORTER') AS platform_role,
                    u.is_superuser
             FROM public.users_externaluseridentity e
             JOIN public.users_user u ON u.id = e.user_id
             WHERE e.provider = $1 AND e.scope = $2 AND e.external_id = $3
             LIMIT 1",
        )
        .bind(PLUGIN_ID)
        .bind(target_scope.to_string())
        .bind(normalized.to_string())
    };
    let mut row = query_with_scope(scope).fetch_optional(pool).await.ok().flatten();
    if row.is_none() && !scope.is_empty() {
        row = query_with_scope("").fetch_optional(pool).await.ok().flatten();
    }
    if row.is_none() {
        row = sqlx::query(
            "SELECT u.id::bigint AS id, u.username, COALESCE(u.first_name, '') AS first_name,
                    COALESCE(u.email, '') AS email, COALESCE(u.platform_role, 'REPORTER') AS platform_role,
                    u.is_superuser
             FROM public.users_externaluseridentity e
             JOIN public.users_user u ON u.id = e.user_id
             WHERE e.provider = $1 AND e.external_id = $2
             LIMIT 1",
        )
        .bind(PLUGIN_ID)
        .bind(normalized)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten();
    }
    let found = row?;
    Some(PlatformUserSummary {
        id: found.try_get("id").unwrap_or_default(),
        username: found.try_get("username").unwrap_or_default(),
        first_name: found.try_get("first_name").unwrap_or_default(),
        email: found.try_get("email").unwrap_or_default(),
        platform_role: found.try_get("platform_role").unwrap_or_default(),
        is_superuser: found.try_get("is_superuser").unwrap_or(false),
    })
}

pub async fn trigger_host_avatar_sync_if_empty(
    state: &LarkPluginState,
    user_id: i64,
    avatar_url: &str,
) {
    let trimmed = avatar_url.trim();
    if trimmed.is_empty() || user_id <= 0 {
        return;
    }
    let url = format!(
        "{}/_internal/host/users/{user_id}/avatar-sync-if-empty",
        state.host_url
    );
    let _ = state
        .http_client
        .post(&url)
        .json(&json!({
            "avatar_url": trimmed,
            "source": PLUGIN_ID
        }))
        .send()
        .await;
}

pub async fn get_feishu_avatar_status_payload(
    state: &LarkPluginState,
    user_id: i64,
) -> Value {
    let global_credentials = load_global_credentials(state).await;
    let Some(pool) = &state.pool else {
        let configured =
            !global_credentials.app_id.is_empty() && !global_credentials.app_secret.is_empty();
        return json!({
            "available": false,
            "bound": false,
            "configured": configured,
            "preview_url": "",
            "feishu_name": "",
            "open_id": "",
            "reason": if configured { "请先绑定飞书账号" } else { "飞书应用尚未配置" },
            "avatar_url": ""
        });
    };

    let (identity, credentials) = find_any_user_identity(state, pool, user_id).await;
    let configured = !credentials.app_id.is_empty() && !credentials.app_secret.is_empty();
    if let Some(record) = identity {
        let preview = record.avatar_url.trim().to_string();
        return json!({
            "available": true,
            "bound": true,
            "configured": configured || !preview.is_empty(),
            "preview_url": preview,
            "feishu_name": record.display_name.trim(),
            "open_id": record.external_id.trim(),
            "reason": "",
            "avatar_url": record.avatar_url.trim()
        });
    }
    if !configured {
        return json!({
            "available": false,
            "bound": false,
            "configured": false,
            "preview_url": "",
            "feishu_name": "",
            "open_id": "",
            "reason": "飞书应用尚未配置",
            "avatar_url": ""
        });
    }
    let open_id = resolve_user_open_id(state, user_id, None).await;
    if !open_id.is_empty() {
        return json!({
            "available": true,
            "bound": false,
            "configured": true,
            "preview_url": "",
            "feishu_name": "",
            "open_id": open_id,
            "reason": "",
            "avatar_url": ""
        });
    }
    json!({
        "available": false,
        "bound": false,
        "configured": true,
        "preview_url": "",
        "feishu_name": "",
        "open_id": "",
        "reason": "请先绑定飞书账号",
        "avatar_url": ""
    })
}

pub async fn fetch_feishu_user_avatar_payload(
    state: &LarkPluginState,
    user_id: i64,
    refresh: bool,
) -> Result<Value, (StatusCode, String)> {
    let status_payload = get_feishu_avatar_status_payload(state, user_id).await;
    if !refresh {
        return Ok(status_payload);
    }
    let Some(pool) = &state.pool else {
        let preview = status_payload
            .get("preview_url")
            .and_then(Value::as_str)
            .unwrap_or("");
        if preview.is_empty() {
            return Err((
                StatusCode::BAD_REQUEST,
                "未能从飞书获取到头像地址，请先绑定飞书账号或检查应用通讯录权限。".to_string(),
            ));
        }
        return Ok(status_payload);
    };

    let (identity, credentials) = find_any_user_identity(state, pool, user_id).await;
    let project_id = identity
        .as_ref()
        .and_then(|record| parse_project_id_from_scope(&record.scope));
    let stored_avatar = identity
        .as_ref()
        .map(|record| record.avatar_url.trim().to_string())
        .unwrap_or_default();
    let mut feishu_name = identity
        .as_ref()
        .map(|record| record.display_name.trim().to_string())
        .unwrap_or_default();
    let mut open_id = identity
        .as_ref()
        .map(|record| record.external_id.trim().to_string())
        .unwrap_or_default();
    let mut fetched_avatar = String::new();

    if identity.is_some() {
        if let Ok(token_info) = get_feishu_user_credentials(state, user_id, project_id).await {
            if !token_info.access_token.is_empty() {
                if let Ok(user_info) =
                    fetch_oauth_user_info(state, &credentials, &token_info.access_token).await
                {
                    fetched_avatar = extract_oauth_avatar_url(&user_info);
                    if let Some(name) = user_info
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

    if fetched_avatar.is_empty() {
        if open_id.is_empty() {
            open_id = resolve_user_open_id(state, user_id, project_id).await;
        }
        if !open_id.is_empty() {
            if let Ok(profile) = fetch_feishu_user_profile(state, &credentials, &open_id).await {
                fetched_avatar = profile
                    .get("avatar_url")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if let Some(name) = profile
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

    if !fetched_avatar.is_empty() {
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
    } else if !stored_avatar.is_empty() {
        fetched_avatar = stored_avatar;
    }

    if fetched_avatar.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "未能从飞书获取到头像地址，请先绑定飞书账号或检查应用通讯录权限。".to_string(),
        ));
    }

    let mut response = status_payload.as_object().cloned().unwrap_or_default();
    response.insert("available".to_string(), json!(true));
    response.insert("preview_url".to_string(), json!(fetched_avatar));
    response.insert("avatar_url".to_string(), json!(fetched_avatar));
    if !feishu_name.is_empty() {
        response.insert("feishu_name".to_string(), json!(feishu_name));
    }
    if !open_id.is_empty() {
        response.insert("open_id".to_string(), json!(open_id));
    }
    Ok(Value::Object(response))
}
