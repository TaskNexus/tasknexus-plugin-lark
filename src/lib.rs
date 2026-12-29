pub mod approval_v4;
pub mod callbacks;
pub mod config;
pub mod docs_service;
pub mod feishu_api;
pub mod notifications;
pub mod oauth;
pub mod security;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path as StdPath, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration as StdDuration;

use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Multipart, Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD as BASE64_STANDARD, URL_SAFE_NO_PAD};
use chrono::{DateTime, Duration, Utc};
use dashmap::DashMap;
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use tower::Layer;
use tower_http::cors::CorsLayer;
use tower_http::normalize_path::{NormalizePath, NormalizePathLayer};
use uuid::Uuid;

pub use config::{GATEWAY_DEFAULT_PORT, GATEWAY_SERVICE_NAME, PLUGIN_ID, api_base_for_domain};

use approval_v4::{
    CreateApprovalInstanceRequest, cancel_approval_instance, create_approval_instance,
    get_approval_definition, get_approval_instance, operate_approval_task,
};
use callbacks::dispatch_feishu_callback_or_event;
use config::{
    FeishuCredentials, URGENT_MODE_NONE, build_chat_applink, build_gateway_apps_payload,
    is_effective_oauth_configured, list_long_connection_app_targets, load_gateway_service,
    load_global_credentials, load_project_config, normalize_domain_checked,
    parse_project_config, parse_project_id_from_scope, push_apps_to_gateway,
    resolve_effective_credentials, resolve_endpoints_with_override,
    serialize_global_config_with_secrets, serialize_project_config_with_secrets,
    validate_and_split_global_config, validate_and_split_project_config,
};
use docs_service::{
    fetch_document_content, get_document_blocks, get_document_raw_content, list_wiki_children,
    list_wiki_spaces,
};
use feishu_api::{
    MAX_FILE_UPLOAD_BYTES, MarkdownCardOptions, build_markdown_card, fetch_bot_info,
    fetch_visible_chats_payload, fetch_visible_users_payload, reply_interactive_card,
    resolve_open_ids_by_emails, send_custom_webhook_card, send_file_message, send_image_message,
    send_interactive_card, send_text_message, send_urgent_notification, upload_feishu_file,
    upload_feishu_image,
};
use notifications::{
    handle_task_manual_intervention_hook, handle_task_terminal_hook,
    handle_task_waiting_approval_hook, handle_task_waiting_interaction_hook,
    handle_test_task_notify_hook, prepare_links_with_feishu_qrcodes,
};
use oauth::{
    IdentityRow, UNBOUND_ACCOUNT_MESSAGE, UNCONFIGURED_OAUTH_MESSAGE,
    build_feishu_auth_environment_map, build_token_extra, exchange_oauth_code,
    extract_oauth_avatar_url, fetch_feishu_user_avatar_payload, fetch_oauth_user_info,
    get_feishu_avatar_status_payload, get_feishu_user_credentials, load_user_identity,
    resolve_user_open_id, serialize_feishu_binding, trigger_host_avatar_sync_if_empty,
};
use security::{
    CallerContext, caller_user_id_optional, constant_time_equal, decrypt_feishu_payload,
    extract_verification_token, is_owner_user, parse_and_verify_http_callback,
    require_authenticated_caller, require_platform_config_edit, verify_gateway_internal_auth,
    verify_project_role,
};

const BIND_STATE_TTL_SECONDS: i64 = 600;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ApprovalCardRequest {
    pub title: String,
    pub subtitle: String,
    pub markdown_body: String,
    pub callback_token: String,
    pub template_color: String,
}

#[derive(Debug, Clone)]
struct PendingBindState {
    user_id: i64,
    project_id: Option<i64>,
    expires_at: DateTime<Utc>,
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
                            "elements": [{
                                "tag": "button",
                                "type": "primary",
                                "text": { "tag": "plain_text", "content": "同意" },
                                "value": { "decision": "approve", "callback_token": request.callback_token }
                            }]
                        },
                        {
                            "tag": "column",
                            "width": "auto",
                            "elements": [{
                                "tag": "button",
                                "type": "danger",
                                "text": { "tag": "plain_text", "content": "拒绝" },
                                "value": { "decision": "reject", "callback_token": request.callback_token }
                            }]
                        }
                    ]
                }
            ]
        }
    }))
}

pub struct LarkPluginState {
    pub pool: Option<PgPool>,
    pub host_url: String,
    pub jwt_secret: String,
    pub data_dir: Option<PathBuf>,
    pub bindings: DashMap<String, Value>,
    pub gateway_token: String,
    pub internal_token: String,
    pub open_api_base_override: Option<String>,
    bind_states: DashMap<String, PendingBindState>,
    pub(crate) tenant_tokens: DashMap<String, (DateTime<Utc>, String)>,
    pub(crate) chats_cache: DashMap<String, (DateTime<Utc>, Vec<Value>)>,
    pub(crate) users_cache: DashMap<String, (DateTime<Utc>, Vec<Value>)>,
    pub(crate) task_threads: DashMap<i64, HashMap<String, String>>,
    pub(crate) approval_statuses: DashMap<String, Value>,
    config_version: RwLock<String>,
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
        let internal_token = std::env::var("PLUGIN_INTERNAL_TOKEN").unwrap_or_default();
        Self {
            pool,
            host_url: host_url.trim_end_matches('/').to_string(),
            jwt_secret,
            data_dir,
            bindings: DashMap::new(),
            gateway_token,
            internal_token,
            open_api_base_override: None,
            bind_states: DashMap::new(),
            tenant_tokens: DashMap::new(),
            chats_cache: DashMap::new(),
            users_cache: DashMap::new(),
            task_threads: DashMap::new(),
            approval_statuses: DashMap::new(),
            config_version: RwLock::new(String::new()),
            http_client: reqwest::Client::builder()
                .timeout(StdDuration::from_secs(15))
                .build()
                .unwrap_or_default(),
        }
    }

    pub fn bump_config_version(&self) -> String {
        let version = Utc::now()
            .timestamp_nanos_opt()
            .unwrap_or_else(|| Utc::now().timestamp_millis() * 1_000_000)
            .to_string();
        if let Ok(mut guard) = self.config_version.write() {
            *guard = version.clone();
        }
        version
    }

    pub fn get_config_version(&self) -> String {
        self.config_version
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }
}

fn error_response(status: StatusCode, detail: String) -> Response {
    (status, Json(json!({ "detail": detail, "error": detail }))).into_response()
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

fn parse_optional_i64(value: Option<&Value>) -> Option<i64> {
    let item = value?;
    match item {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    }
}

pub fn build_user_avatar_url(user_id: i64, avatar_file: &str) -> String {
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

pub fn issue_jwt_pair(user_id: i64, jwt_secret: &str) -> Result<(String, String), String> {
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

async fn list_accessible_projects(
    pool: &PgPool,
    user_id: i64,
    role_header: &str,
) -> Vec<(i64, String)> {
    let rows = if is_owner_user(pool, user_id, role_header).await {
        sqlx::query(
            "SELECT id::bigint AS id, name FROM public.projects_project ORDER BY name ASC, id ASC",
        )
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

async fn resolve_optional_project_for_caller(
    state: &LarkPluginState,
    caller: &CallerContext,
    raw_project_id: Option<&str>,
    minimum_role: &str,
) -> Result<Option<i64>, (StatusCode, String)> {
    let Some(raw) = raw_project_id.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let project_id = raw
        .parse::<i64>()
        .map_err(|_| (StatusCode::FORBIDDEN, "请指定有效的项目 ID。".to_string()))?;
    verify_project_role(state.pool.as_ref(), caller, project_id, minimum_role).await?;
    Ok(Some(project_id))
}

pub fn build_router(state: Arc<LarkPluginState>) -> Router {
    Router::new()
        .route("/_internal/health", get(internal_health))
        .route(
            "/_internal/config/global/serialize",
            post(internal_config_global_serialize),
        )
        .route(
            "/_internal/config/global/validate_and_split",
            post(internal_config_global_validate_and_split),
        )
        .route(
            "/_internal/config/global/after_save",
            post(internal_config_after_save),
        )
        .route(
            "/_internal/config/project/serialize",
            post(internal_config_project_serialize),
        )
        .route(
            "/_internal/config/project/validate_and_split",
            post(internal_config_project_validate_and_split),
        )
        .route(
            "/_internal/config/project/after_save",
            post(internal_config_after_save),
        )
        .route("/_internal/hooks/task_terminal", post(internal_hook_task_terminal))
        .route("/_internal/hooks/task_notify", post(internal_hook_task_terminal))
        .route(
            "/_internal/hooks/test_task_notify",
            post(internal_hook_test_task_notify),
        )
        .route(
            "/_internal/hooks/task_manual_intervention",
            post(internal_hook_manual_intervention),
        )
        .route(
            "/_internal/hooks/task_waiting_approval",
            post(internal_hook_waiting_approval),
        )
        .route(
            "/_internal/hooks/task_waiting_interaction",
            post(internal_hook_waiting_interaction),
        )
        .route(
            "/_internal/third_party_accounts/resolve_env",
            post(internal_third_party_resolve_env),
        )
        .route(
            "/_internal/third_party_accounts/status",
            post(internal_third_party_status),
        )
        .route(
            "/_internal/third_party_accounts/check_binding",
            post(internal_third_party_status),
        )
        .route(
            "/_internal/components/{component_code}/execute",
            post(internal_execute_component).layer(DefaultBodyLimit::max(48 * 1024 * 1024)),
        )
        .route(
            "/_internal/mcp/{tool_name}/call",
            post(internal_call_mcp).layer(DefaultBodyLimit::max(48 * 1024 * 1024)),
        )
        .route(
            "/_internal/services/{service_name}/call",
            post(internal_call_service).layer(DefaultBodyLimit::max(48 * 1024 * 1024)),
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
        .route(
            "/api/feishu/send-file",
            post(send_file).layer(DefaultBodyLimit::max(48 * 1024 * 1024)),
        )
        .route(
            "/api/feishu/approvals/definitions/{approval_code}",
            get(http_get_approval_definition),
        )
        .route(
            "/api/feishu/approvals/instances",
            post(http_create_approval_instance),
        )
        .route(
            "/api/feishu/approvals/instances/{instance_code}",
            get(http_get_approval_instance),
        )
        .route(
            "/api/feishu/approvals/instances/{instance_code}/cancel",
            post(http_cancel_approval_instance),
        )
        .route(
            "/api/feishu/approvals/tasks/approve",
            post(http_approve_approval_task),
        )
        .route(
            "/api/feishu/approvals/tasks/reject",
            post(http_reject_approval_task),
        )
        .route("/api/feishu/card-callback", post(handle_card_callback_global))
        .route(
            "/api/feishu/card-callback/{project_id}",
            post(handle_card_callback_project),
        )
        .route("/api/feishu/events", post(handle_card_callback_global))
        .route(
            "/api/feishu/events/{project_id}",
            post(handle_card_callback_project),
        )
        .route("/api/feishu/internal/ws-apps", get(internal_ws_apps))
        .route("/api/feishu/internal/ws-event", post(internal_ws_event))
        .layer(CorsLayer::permissive())
        .with_state(state)
}

pub fn build_service(state: Arc<LarkPluginState>) -> NormalizePath<Router> {
    NormalizePathLayer::trim_trailing_slash().layer(build_router(state))
}

async fn internal_health() -> Json<Value> {
    Json(json!({
        "ok": true,
        "plugin_id": PLUGIN_ID,
        "version": env!("CARGO_PKG_VERSION")
    }))
}

async fn internal_config_global_serialize(
    State(state): State<Arc<LarkPluginState>>,
    Json(body): Json<Value>,
) -> Response {
    let raw_config = body.get("config").cloned().unwrap_or_else(|| json!({}));
    let raw_secrets = body.get("secrets").cloned().unwrap_or_else(|| json!({}));
    match serialize_global_config_with_secrets(&state, &raw_config, &raw_secrets).await {
        Ok(serialized) => Json(json!({ "config": serialized })).into_response(),
        Err(error) => error_response(StatusCode::BAD_REQUEST, error),
    }
}

async fn internal_config_global_validate_and_split(
    State(state): State<Arc<LarkPluginState>>,
    Json(body): Json<Value>,
) -> Response {
    let raw_config = body
        .get("raw_config")
        .or_else(|| body.get("config"))
        .cloned()
        .unwrap_or(Value::Null);
    let existing_config = body
        .get("existing_config")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let existing_secrets = body
        .get("existing_secrets")
        .cloned()
        .unwrap_or_else(|| json!({}));
    match validate_and_split_global_config(&state, &raw_config, &existing_config, &existing_secrets)
        .await
    {
        Ok((config, secrets)) => Json(json!({ "config": config, "secrets": secrets })).into_response(),
        Err(error) => {
            let status = if error.contains("加密") {
                StatusCode::BAD_GATEWAY
            } else {
                StatusCode::BAD_REQUEST
            };
            error_response(status, error)
        }
    }
}

async fn internal_config_project_serialize(
    State(state): State<Arc<LarkPluginState>>,
    Json(body): Json<Value>,
) -> Response {
    let raw_config = body.get("config").cloned().unwrap_or_else(|| json!({}));
    let raw_secrets = body.get("secrets").cloned().unwrap_or_else(|| json!({}));
    match serialize_project_config_with_secrets(&state, &raw_config, &raw_secrets).await {
        Ok(serialized) => Json(json!({ "config": serialized })).into_response(),
        Err(error) => error_response(StatusCode::BAD_REQUEST, error),
    }
}

async fn internal_config_project_validate_and_split(
    State(state): State<Arc<LarkPluginState>>,
    Json(body): Json<Value>,
) -> Response {
    let raw_config = body
        .get("raw_config")
        .or_else(|| body.get("config"))
        .cloned()
        .unwrap_or(Value::Null);
    let existing_config = body
        .get("existing_config")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let existing_secrets = body
        .get("existing_secrets")
        .cloned()
        .unwrap_or_else(|| json!({}));
    match validate_and_split_project_config(
        &state,
        &raw_config,
        &existing_config,
        &existing_secrets,
    )
    .await
    {
        Ok((config, secrets)) => Json(json!({ "config": config, "secrets": secrets })).into_response(),
        Err(error) => {
            let status = if error.contains("加密") {
                StatusCode::BAD_GATEWAY
            } else {
                StatusCode::BAD_REQUEST
            };
            error_response(status, error)
        }
    }
}

async fn internal_config_after_save(
    State(state): State<Arc<LarkPluginState>>,
    Json(_body): Json<Value>,
) -> Response {
    let config_version = state.bump_config_version();
    let sync = push_apps_to_gateway(&state).await;
    Json(json!({
        "ok": true,
        "config_version": config_version,
        "gateway_sync": sync
    }))
    .into_response()
}

async fn internal_hook_task_terminal(
    State(state): State<Arc<LarkPluginState>>,
    Json(payload): Json<Value>,
) -> Response {
    Json(handle_task_terminal_hook(&state, &payload).await).into_response()
}

async fn internal_hook_test_task_notify(
    State(state): State<Arc<LarkPluginState>>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Response {
    let user_id = caller_user_id_optional(&headers);
    Json(handle_test_task_notify_hook(&state, &payload, user_id).await).into_response()
}

async fn internal_hook_manual_intervention(
    State(state): State<Arc<LarkPluginState>>,
    Json(payload): Json<Value>,
) -> Response {
    Json(handle_task_manual_intervention_hook(&state, &payload).await).into_response()
}

async fn internal_hook_waiting_approval(
    State(state): State<Arc<LarkPluginState>>,
    Json(payload): Json<Value>,
) -> Response {
    Json(handle_task_waiting_approval_hook(&state, &payload).await).into_response()
}

async fn internal_hook_waiting_interaction(
    State(state): State<Arc<LarkPluginState>>,
    Json(payload): Json<Value>,
) -> Response {
    Json(handle_task_waiting_interaction_hook(&state, &payload).await).into_response()
}

async fn internal_third_party_status(
    State(state): State<Arc<LarkPluginState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let user_id =
        parse_optional_i64(body.get("user_id")).or_else(|| caller_user_id_optional(&headers));
    let project_id = parse_optional_i64(body.get("project_id").or_else(|| body.get("project")));
    let credentials = resolve_effective_credentials(&state, project_id).await;
    let configured = is_effective_oauth_configured(&credentials);
    let bound = match user_id {
        Some(uid) => {
            if let Some(pool) = &state.pool {
                load_user_identity(pool, uid, &credentials.identity_scope)
                    .await
                    .is_some()
            } else {
                state
                    .bindings
                    .get(&format!("{uid}:{}", credentials.identity_scope))
                    .or_else(|| state.bindings.get(&uid.to_string()))
                    .is_some()
            }
        }
        None => false,
    };
    Json(json!({
        "provider": PLUGIN_ID,
        "configured": configured,
        "bound": bound,
        "unconfigured_message": UNCONFIGURED_OAUTH_MESSAGE,
        "unbound_message": UNBOUND_ACCOUNT_MESSAGE
    }))
    .into_response()
}

async fn internal_third_party_resolve_env(
    State(state): State<Arc<LarkPluginState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Some(provider) = body.get("provider").and_then(Value::as_str).map(str::trim) {
        if !provider.is_empty() && provider != PLUGIN_ID {
            return error_response(
                StatusCode::BAD_REQUEST,
                format!("不支持的第三方账号提供方：{provider}"),
            );
        }
    }
    let user_id =
        parse_optional_i64(body.get("user_id")).or_else(|| caller_user_id_optional(&headers));
    let project_id = parse_optional_i64(body.get("project_id").or_else(|| body.get("project")));
    let credentials = resolve_effective_credentials(&state, project_id).await;
    let configured = is_effective_oauth_configured(&credentials);
    if !configured {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "provider": PLUGIN_ID,
                "configured": false,
                "bound": false,
                "error": UNCONFIGURED_OAUTH_MESSAGE,
                "detail": UNCONFIGURED_OAUTH_MESSAGE
            })),
        )
            .into_response();
    }

    let Some(uid) = user_id else {
        let message = "当前工作流需要飞书账号授权，请先登录并绑定飞书账号。";
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "provider": PLUGIN_ID,
                "configured": true,
                "bound": false,
                "error": message,
                "detail": message
            })),
        )
            .into_response();
    };

    if body
        .get("check_only")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        let bound = if let Some(pool) = &state.pool {
            load_user_identity(pool, uid, &credentials.identity_scope)
                .await
                .is_some()
        } else {
            state
                .bindings
                .get(&format!("{uid}:{}", credentials.identity_scope))
                .or_else(|| state.bindings.get(&uid.to_string()))
                .is_some()
        };
        if !bound {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "provider": PLUGIN_ID,
                    "configured": true,
                    "bound": false,
                    "error": UNBOUND_ACCOUNT_MESSAGE,
                    "detail": UNBOUND_ACCOUNT_MESSAGE
                })),
            )
                .into_response();
        }
        return Json(json!({
            "provider": PLUGIN_ID,
            "configured": true,
            "bound": true
        }))
        .into_response();
    }

    match get_feishu_user_credentials(&state, uid, project_id).await {
        Ok(user_credentials) => {
            let env_map = build_feishu_auth_environment_map(&user_credentials);
            Json(json!({
                "provider": PLUGIN_ID,
                "configured": true,
                "bound": true,
                "env": env_map
            }))
            .into_response()
        }
        Err((StatusCode::NOT_FOUND, _)) => (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "provider": PLUGIN_ID,
                "configured": true,
                "bound": false,
                "error": UNBOUND_ACCOUNT_MESSAGE,
                "detail": UNBOUND_ACCOUNT_MESSAGE
            })),
        )
            .into_response(),
        Err((status, message)) => error_response(status, message),
    }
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
        let caller = match require_authenticated_caller(&headers) {
            Ok(context) => context,
            Err(_) => {
                return error_response(
                    StatusCode::UNAUTHORIZED,
                    "绑定项目飞书账号需要先登录。".to_string(),
                );
            }
        };
        let project_id = match resolve_optional_project_for_caller(
            &state,
            &caller,
            Some(raw_project_id),
            "REPORTER",
        )
        .await
        {
            Ok(Some(identifier)) => identifier,
            Ok(None) => unreachable!(),
            Err((status, message)) => return error_response(status, message),
        };
        resolved_project_id = Some(project_id);
        if oauth_state.is_empty() {
            let mut random_bytes = [0u8; 24];
            rand::thread_rng().fill_bytes(&mut random_bytes);
            let token = URL_SAFE_NO_PAD.encode(random_bytes);
            oauth_state = format!("feishu_bind:{token}");
            state.bind_states.insert(
                oauth_state.clone(),
                PendingBindState {
                    user_id: caller.user_id,
                    project_id: Some(project_id),
                    expires_at: Utc::now() + Duration::seconds(BIND_STATE_TTL_SECONDS),
                },
            );
        }
    }

    let credentials = resolve_effective_credentials(&state, resolved_project_id).await;
    if credentials.app_id.is_empty() || credentials.redirect_uri.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "飞书应用 App ID 或 Redirect URI 未配置。".to_string(),
        );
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
        return error_response(
            StatusCode::BAD_REQUEST,
            "飞书应用 App ID 或 Redirect URI 未配置。".to_string(),
        );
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
        return error_response(StatusCode::BAD_REQUEST, "缺少授权码 code。".to_string());
    }
    let Some(pool) = &state.pool else {
        return Json(json!({ "ok": true, "code": code })).into_response();
    };
    let credentials = load_global_credentials(&state).await;
    let token_data = match exchange_oauth_code(&state, &credentials, code).await {
        Ok(data) => data,
        Err(detail) => return error_response(StatusCode::BAD_REQUEST, detail),
    };
    let access_token = token_data
        .get("access_token")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if access_token.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "获取飞书访问令牌失败。".to_string(),
        );
    }
    let user_info = match fetch_oauth_user_info(&state, &credentials, access_token).await {
        Ok(info) => info,
        Err(detail) => return error_response(StatusCode::BAD_REQUEST, detail),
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
        return error_response(
            StatusCode::BAD_REQUEST,
            "获取飞书用户信息失败。".to_string(),
        );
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
        let username: String =
            sqlx::query_scalar("SELECT username FROM public.users_user WHERE id = $1 LIMIT 1")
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
            Ok(identifier) => identifier,
            Err(error) => {
                return error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("飞书登录失败：{error}"),
                );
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
    let extra = match build_token_extra(&state, &token_data, existing_extra.as_ref(), &credentials)
        .await
    {
        Ok(value) => value,
        Err(error) => return error_response(StatusCode::BAD_GATEWAY, error),
    };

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

    trigger_host_avatar_sync_if_empty(&state, user_id, &avatar_url).await;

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
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, error),
    }
}

async fn bind_account(
    State(state): State<Arc<LarkPluginState>>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Response {
    let caller = match require_authenticated_caller(&headers) {
        Ok(context) => context,
        Err((status, message)) => return error_response(status, message),
    };
    let Some(pool) = &state.pool else {
        let open_id = payload
            .get("open_id")
            .and_then(Value::as_str)
            .unwrap_or("ou_bound");
        let avatar_url = payload
            .get("avatar_url")
            .and_then(Value::as_str)
            .unwrap_or("");
        let record = json!({
            "user_id": caller.user_id,
            "bound": true,
            "open_id": open_id,
            "feishu_name": payload.get("feishu_name").and_then(Value::as_str).unwrap_or(&caller.username),
            "feishu_avatar_url": avatar_url,
            "extra": payload.get("extra").cloned().unwrap_or_else(|| json!({})),
            "updated_at": Utc::now()
        });
        state
            .bindings
            .insert(caller.user_id.to_string(), record.clone());
        trigger_host_avatar_sync_if_empty(&state, caller.user_id, avatar_url).await;
        return Json(record).into_response();
    };

    let code = payload
        .get("code")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if code.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "缺少授权码 code。".to_string());
    }
    let oauth_state = payload
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let mut effective_project_id = parse_optional_i64(payload.get("project_id"));
    if !oauth_state.is_empty() {
        if let Some((_, pending)) = state.bind_states.remove(oauth_state) {
            if pending.user_id != caller.user_id {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "飞书绑定状态与当前登录用户不匹配，请重新发起绑定。".to_string(),
                );
            }
            if pending.expires_at >= Utc::now() && pending.project_id.is_some() {
                effective_project_id = pending.project_id;
            }
        }
    }
    if let Some(project_id) = effective_project_id {
        if let Err((status, message)) =
            verify_project_role(Some(pool), &caller, project_id, "REPORTER").await
        {
            return error_response(status, message);
        }
    }

    let credentials = resolve_effective_credentials(&state, effective_project_id).await;
    let token_data = match exchange_oauth_code(&state, &credentials, code).await {
        Ok(data) => data,
        Err(detail) => return error_response(StatusCode::BAD_REQUEST, detail),
    };
    let access_token = token_data
        .get("access_token")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if access_token.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "获取飞书访问令牌失败。".to_string(),
        );
    }
    let user_info = match fetch_oauth_user_info(&state, &credentials, access_token).await {
        Ok(info) => info,
        Err(detail) => return error_response(StatusCode::BAD_REQUEST, detail),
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
        return error_response(
            StatusCode::BAD_REQUEST,
            "获取飞书用户 open_id 失败。".to_string(),
        );
    }
    let conflict: Option<i64> = sqlx::query_scalar(
        "SELECT id::bigint FROM public.users_externaluseridentity
         WHERE provider = $1 AND scope = $2 AND external_id = $3 AND user_id <> $4
         LIMIT 1",
    )
    .bind(PLUGIN_ID)
    .bind(&credentials.identity_scope)
    .bind(&open_id)
    .bind(caller.user_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    if conflict.is_some() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "该飞书账号已绑定其他用户。".to_string(),
        );
    }
    let existing_extra: Option<Value> = sqlx::query_scalar(
        "SELECT extra FROM public.users_externaluseridentity
         WHERE user_id = $1 AND provider = $2 AND scope = $3 LIMIT 1",
    )
    .bind(caller.user_id)
    .bind(PLUGIN_ID)
    .bind(&credentials.identity_scope)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    let extra = match build_token_extra(&state, &token_data, existing_extra.as_ref(), &credentials)
        .await
    {
        Ok(value) => value,
        Err(error) => return error_response(StatusCode::BAD_GATEWAY, error),
    };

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
    .bind(caller.user_id)
    .bind(PLUGIN_ID)
    .bind(&credentials.identity_scope)
    .bind(&open_id)
    .bind(&union_id)
    .bind(&name)
    .bind(&avatar_url)
    .bind(&extra)
    .execute(pool)
    .await;

    trigger_host_avatar_sync_if_empty(&state, caller.user_id, &avatar_url).await;

    Json(json!({
        "message": "飞书账号绑定成功",
        "feishu_name": name,
        "open_id": open_id,
        "project_id": effective_project_id
    }))
    .into_response()
}

async fn unbind_account(
    State(state): State<Arc<LarkPluginState>>,
    headers: HeaderMap,
    payload: Option<Json<Value>>,
) -> Response {
    let caller = match require_authenticated_caller(&headers) {
        Ok(context) => context,
        Err((status, message)) => return error_response(status, message),
    };
    let Some(pool) = &state.pool else {
        state.bindings.remove(&caller.user_id.to_string());
        return Json(json!({ "ok": true, "bound": false })).into_response();
    };
    let project_id = payload
        .as_ref()
        .and_then(|body| parse_optional_i64(body.0.get("project_id")));
    if let Some(pid) = project_id {
        if let Err((status, message)) =
            verify_project_role(Some(pool), &caller, pid, "REPORTER").await
        {
            return error_response(status, message);
        }
    }
    let credentials = resolve_effective_credentials(&state, project_id).await;
    let deleted = sqlx::query(
        "DELETE FROM public.users_externaluseridentity
         WHERE user_id = $1 AND provider = $2 AND scope = $3",
    )
    .bind(caller.user_id)
    .bind(PLUGIN_ID)
    .bind(&credentials.identity_scope)
    .execute(pool)
    .await
    .map(|result| result.rows_affected())
    .unwrap_or(0);
    if deleted == 0 {
        return error_response(
            StatusCode::BAD_REQUEST,
            "当前尚未绑定飞书账号。".to_string(),
        );
    }
    Json(json!({ "message": "飞书账号已解绑" })).into_response()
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
    let caller = match require_authenticated_caller(&headers) {
        Ok(context) => context,
        Err((status, message)) => return error_response(status, message),
    };
    let project_id = match resolve_optional_project_for_caller(
        &state,
        &caller,
        query.project_id.as_deref(),
        "REPORTER",
    )
    .await
    {
        Ok(identifier) => identifier,
        Err((status, message)) => return error_response(status, message),
    };
    let Some(pool) = &state.pool else {
        return match state.bindings.get(&caller.user_id.to_string()) {
            Some(record) => Json(record.clone()).into_response(),
            None => Json(json!({ "bound": false })).into_response(),
        };
    };
    let credentials = resolve_effective_credentials(&state, project_id).await;
    let configured = is_effective_oauth_configured(&credentials);
    let identity = load_user_identity(pool, caller.user_id, &credentials.identity_scope).await;
    Json(serialize_feishu_binding(
        identity.as_ref(),
        None,
        configured,
        &credentials.domain,
        &credentials.app_id,
    ))
    .into_response()
}

async fn list_accounts(
    State(state): State<Arc<LarkPluginState>>,
    headers: HeaderMap,
) -> Response {
    let caller = match require_authenticated_caller(&headers) {
        Ok(context) => context,
        Err((status, message)) => return error_response(status, message),
    };
    let global_credentials = load_global_credentials(&state).await;
    let global_configured = is_effective_oauth_configured(&global_credentials);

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

    let global_identity = load_user_identity(pool, caller.user_id, "").await;
    let global_binding = serialize_feishu_binding(
        global_identity.as_ref(),
        None,
        global_configured,
        &global_credentials.domain,
        &global_credentials.app_id,
    );

    let projects = list_accessible_projects(pool, caller.user_id, &caller.role).await;
    let mut project_bindings = Vec::new();
    if !projects.is_empty() {
        let scoped_rows = sqlx::query(
            "SELECT scope, external_id, union_id, display_name, avatar_url, extra, updated_at
             FROM public.users_externaluseridentity
             WHERE user_id = $1 AND provider = $2 AND scope <> '' AND external_id <> ''",
        )
        .bind(caller.user_id)
        .bind(PLUGIN_ID)
        .fetch_all(pool)
        .await
        .unwrap_or_default();
        let mut identities_by_project: HashMap<i64, IdentityRow> = HashMap::new();
        for row in scoped_rows {
            let scope: String = row.try_get("scope").unwrap_or_default();
            if let Some(project_id) = parse_project_id_from_scope(&scope) {
                identities_by_project.insert(
                    project_id,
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
    let caller = match require_authenticated_caller(&headers) {
        Ok(context) => context,
        Err((status, message)) => return error_response(status, message),
    };
    let refresh = parse_bool_flag(query.refresh.as_deref());
    match fetch_feishu_user_avatar_payload(&state, caller.user_id, refresh).await {
        Ok(payload) => Json(payload).into_response(),
        Err((status, message)) => error_response(status, message),
    }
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

async fn fetch_worker_status_payload(state: &LarkPluginState, project_id: Option<i64>) -> Value {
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
        "configured": !credentials.app_id.is_empty() && !credentials.app_secret.is_empty(),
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
    let caller = match require_authenticated_caller(&headers) {
        Ok(context) => context,
        Err((status, message)) => return error_response(status, message),
    };
    let project_id = match resolve_optional_project_for_caller(
        &state,
        &caller,
        query.project_id.as_deref(),
        "REPORTER",
    )
    .await
    {
        Ok(identifier) => identifier,
        Err((status, message)) => return error_response(status, message),
    };
    Json(fetch_worker_status_payload(&state, project_id).await).into_response()
}

async fn list_bound_users(
    State(state): State<Arc<LarkPluginState>>,
    headers: HeaderMap,
    Query(query): Query<OptionalProjectQuery>,
) -> Response {
    let caller = match require_authenticated_caller(&headers) {
        Ok(context) => context,
        Err((status, message)) => return error_response(status, message),
    };
    let project_id = match resolve_optional_project_for_caller(
        &state,
        &caller,
        query.project_id.as_deref(),
        "REPORTER",
    )
    .await
    {
        Ok(identifier) => identifier,
        Err((status, message)) => return error_response(status, message),
    };
    let Some(pool) = &state.pool else {
        let items: Vec<Value> = state.bindings.iter().map(|entry| entry.clone()).collect();
        return Json(Value::Array(items)).into_response();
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
        let identifier: i64 = row.try_get("id").unwrap_or_default();
        let username: String = row.try_get("username").unwrap_or_default();
        let first_name: String = row.try_get("first_name").unwrap_or_default();
        let feishu_name: String = row.try_get("feishu_name").unwrap_or_default();
        let feishu_openid: String = row.try_get("feishu_openid").unwrap_or_default();
        let avatar_file: String = row.try_get("avatar_file").unwrap_or_default();
        let identity_avatar_url: String = row.try_get("identity_avatar_url").unwrap_or_default();
        let user_avatar = build_user_avatar_url(identifier, &avatar_file);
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
        bound_ids.insert(identifier);
        items.push((
            sort_primary,
            username.to_lowercase(),
            identifier,
            json!({
                "id": identifier,
                "username": username,
                "first_name": first_name,
                "feishu_name": feishu_name,
                "feishu_openid": feishu_openid,
                "avatar_url": avatar_url,
                "source": "bound"
            }),
        ));
    }

    if credentials.auto_match_email
        && !credentials.app_id.is_empty()
        && !credentials.app_secret.is_empty()
    {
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
            let identifier: i64 = row.try_get("id").unwrap_or_default();
            if bound_ids.contains(&identifier) {
                continue;
            }
            let email: String = row.try_get("email").unwrap_or_default();
            let normalized = email.trim().to_ascii_lowercase();
            if !normalized.is_empty() && normalized.contains('@') {
                email_to_user.insert(
                    normalized,
                    (
                        identifier,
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
                if let Some((identifier, username, first_name, avatar_file)) =
                    email_to_user.get(&email)
                {
                    let feishu_name = if !first_name.is_empty() {
                        first_name.clone()
                    } else {
                        username.clone()
                    };
                    let avatar_url = build_user_avatar_url(*identifier, avatar_file);
                    items.push((
                        feishu_name.to_lowercase(),
                        username.to_lowercase(),
                        *identifier,
                        json!({
                            "id": identifier,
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
    let caller = match require_authenticated_caller(&headers) {
        Ok(context) => context,
        Err((status, message)) => return error_response(status, message),
    };
    let project_id = match resolve_optional_project_for_caller(
        &state,
        &caller,
        query.project_id.as_deref(),
        "REPORTER",
    )
    .await
    {
        Ok(identifier) => identifier,
        Err((status, message)) => return error_response(status, message),
    };
    let credentials = resolve_effective_credentials(&state, project_id).await;
    let force_refresh = parse_bool_flag(query.refresh.as_deref());
    Json(fetch_visible_users_payload(&state, &credentials, force_refresh).await).into_response()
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
    let caller = match require_authenticated_caller(&headers) {
        Ok(context) => context,
        Err((status, message)) => return error_response(status, message),
    };
    let project_id = match resolve_optional_project_for_caller(
        &state,
        &caller,
        query.project_id.as_deref(),
        "REPORTER",
    )
    .await
    {
        Ok(identifier) => identifier,
        Err((status, message)) => return error_response(status, message),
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
    let caller = match require_authenticated_caller(&headers) {
        Ok(context) => context,
        Err((status, message)) => return error_response(status, message),
    };
    let raw_project_id = query.project_id.as_deref().unwrap_or("").trim();
    if raw_project_id.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "缺少 project_id 参数。".to_string());
    }
    let project_id = match resolve_optional_project_for_caller(
        &state,
        &caller,
        Some(raw_project_id),
        "REPORTER",
    )
    .await
    {
        Ok(Some(identifier)) => identifier,
        Ok(None) => unreachable!(),
        Err((status, message)) => return error_response(status, message),
    };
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
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Response {
    let caller = match require_authenticated_caller(&headers) {
        Ok(context) => context,
        Err((status, message)) => return error_response(status, message),
    };
    let project_id = parse_optional_i64(payload.get("project_id"));
    if let Some(pid) = project_id {
        if let Err((status, message)) =
            verify_project_role(state.pool.as_ref(), &caller, pid, "MAINTAINER").await
        {
            return error_response(status, message);
        }
    } else if let Err((status, message)) =
        require_platform_config_edit(state.pool.as_ref(), &caller).await
    {
        return error_response(status, message);
    }

    let saved = resolve_effective_credentials(&state, project_id).await;
    let raw_domain = payload
        .get("domain")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .or(Some(saved.domain.as_str()));
    let domain = match normalize_domain_checked(raw_domain) {
        Ok(value) => value,
        Err(detail) => return error_response(StatusCode::BAD_REQUEST, detail),
    };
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
    let endpoints =
        resolve_endpoints_with_override(&domain, state.open_api_base_override.as_deref());
    let test_credentials = FeishuCredentials {
        domain: domain.clone(),
        app_id: incoming_app_id,
        app_secret: effective_secret,
        endpoints,
        ..saved
    };

    match fetch_bot_info(&state, &test_credentials).await {
        Ok(bot) => Json(json!({
            "ok": true,
            "domain": domain,
            "bot": bot
        }))
        .into_response(),
        Err(detail) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "detail": detail })),
        )
            .into_response(),
    }
}

async fn send_test_card(
    State(state): State<Arc<LarkPluginState>>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Response {
    let caller = match require_authenticated_caller(&headers) {
        Ok(context) => context,
        Err((status, message)) => return error_response(status, message),
    };
    let project_id = parse_optional_i64(payload.get("project_id"));
    if let Some(pid) = project_id {
        if let Err((status, message)) =
            verify_project_role(state.pool.as_ref(), &caller, pid, "MAINTAINER").await
        {
            return error_response(status, message);
        }
    } else if let Err((status, message)) =
        require_platform_config_edit(state.pool.as_ref(), &caller).await
    {
        return error_response(status, message);
    }

    let target_type = payload
        .get("target_type")
        .and_then(Value::as_str)
        .unwrap_or("self")
        .trim()
        .to_ascii_lowercase();
    let target_id = payload
        .get("target_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let display_username = if caller.username.trim().is_empty() {
        format!("user_{}", caller.user_id)
    } else {
        caller.username.clone()
    };
    let card = build_markdown_card(&MarkdownCardOptions::simple(
        "✅ TaskNexus 飞书集成测试卡片".to_string(),
        format!(
            "该消息由 **{display_username}** 在 TaskNexus 飞书配置诊断面板发起，说明当前飞书应用凭证与消息推送链路工作正常。"
        ),
        "green".to_string(),
        String::new(),
    ));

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
            Ok(_) => Json(
                json!({ "ok": true, "message": "测试卡片已发送至自定义群机器人 Webhook" }),
            )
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
            return error_response(
                StatusCode::BAD_REQUEST,
                "请提供目标群聊 chat_id。".to_string(),
            );
        }
        ("chat_id", target_id)
    } else {
        let open_id = if !target_id.is_empty() {
            target_id
        } else {
            resolve_user_open_id(&state, caller.user_id, project_id).await
        };
        if open_id.is_empty() {
            return error_response(
                StatusCode::BAD_REQUEST,
                "当前账号尚未绑定飞书且未能通过邮箱自动匹配，请先绑定飞书或指定目标 open_id。"
                    .to_string(),
            );
        }
        ("open_id", open_id)
    };

    match send_interactive_card(
        &state,
        &credentials,
        receive_id_type,
        &receive_id,
        &card,
        None,
        None,
    )
    .await
    {
        Ok(sent) => Json(json!({
            "ok": true,
            "message": "测试卡片发送成功",
            "message_id": sent.get("message_id").and_then(Value::as_str).unwrap_or("").trim()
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
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Response {
    let caller = match require_authenticated_caller(&headers) {
        Ok(context) => context,
        Err((status, message)) => return error_response(status, message),
    };
    let mut receive_id_type = "chat_id".to_string();
    let mut receive_id = String::new();
    let mut project_id_raw: Option<String> = None;
    let mut file_name = String::new();
    let mut file_type = String::new();
    let mut file_bytes = Vec::new();
    while let Ok(Some(field)) = multipart.next_field().await {
        let name = field.name().unwrap_or("").to_string();
        if name == "receive_id_type" {
            receive_id_type = field
                .text()
                .await
                .unwrap_or_else(|_| "chat_id".to_string())
                .trim()
                .to_string();
        } else if name == "receive_id" {
            receive_id = field.text().await.unwrap_or_default().trim().to_string();
        } else if name == "project_id" {
            project_id_raw = field.text().await.ok();
        } else if name == "file_type" {
            file_type = field.text().await.unwrap_or_default().trim().to_string();
        } else if name == "file" {
            file_name = field.file_name().unwrap_or("attachment.bin").to_string();
            file_bytes = field
                .bytes()
                .await
                .map(|bytes| bytes.to_vec())
                .unwrap_or_default();
        }
    }
    let project_id = match resolve_optional_project_for_caller(
        &state,
        &caller,
        project_id_raw.as_deref(),
        "REPORTER",
    )
    .await
    {
        Ok(identifier) => identifier,
        Err((status, message)) => return error_response(status, message),
    };
    if receive_id.is_empty() || file_bytes.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "请提供 file 与 receive_id。".to_string(),
        );
    }
    if file_bytes.len() > MAX_FILE_UPLOAD_BYTES {
        return error_response(
            StatusCode::BAD_REQUEST,
            "飞书 IM 文件上传大小不能超过 30 MB。".to_string(),
        );
    }
    let credentials = resolve_effective_credentials(&state, project_id).await;
    let file_key = match upload_feishu_file(
        &state,
        &credentials,
        file_bytes,
        &file_name,
        &file_type,
        None,
    )
    .await
    {
        Ok(key) => key,
        Err(detail) => return error_response(StatusCode::BAD_REQUEST, detail),
    };
    let sent = match send_file_message(
        &state,
        &credentials,
        &receive_id_type,
        &receive_id,
        &file_key,
        None,
    )
    .await
    {
        Ok(data) => data,
        Err(detail) => return error_response(StatusCode::BAD_REQUEST, detail),
    };
    let message_id = sent
        .get("message_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    Json(json!({ "file_key": file_key, "message_id": message_id })).into_response()
}

async fn http_get_approval_definition(
    State(state): State<Arc<LarkPluginState>>,
    headers: HeaderMap,
    Path(approval_code): Path<String>,
    Query(query): Query<OptionalProjectQuery>,
) -> Response {
    let caller = match require_authenticated_caller(&headers) {
        Ok(context) => context,
        Err((status, message)) => return error_response(status, message),
    };
    let project_id = match resolve_optional_project_for_caller(
        &state,
        &caller,
        query.project_id.as_deref(),
        "REPORTER",
    )
    .await
    {
        Ok(identifier) => identifier,
        Err((status, message)) => return error_response(status, message),
    };
    match get_approval_definition(&state, &approval_code, project_id, None).await {
        Ok(detail) => Json(detail).into_response(),
        Err(detail) => error_response(StatusCode::BAD_REQUEST, detail),
    }
}

async fn http_create_approval_instance(
    State(state): State<Arc<LarkPluginState>>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Response {
    let caller = match require_authenticated_caller(&headers) {
        Ok(context) => context,
        Err((status, message)) => return error_response(status, message),
    };
    let project_id = parse_optional_i64(payload.get("project_id"));
    if let Some(pid) = project_id {
        if let Err((status, message)) =
            verify_project_role(state.pool.as_ref(), &caller, pid, "REPORTER").await
        {
            return error_response(status, message);
        }
    }
    let approval_code = payload
        .get("approval_code")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let mut open_id = payload
        .get("open_id")
        .or_else(|| payload.get("applicant_id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if open_id.is_empty() {
        open_id = resolve_user_open_id(&state, caller.user_id, project_id).await;
    }
    let request = CreateApprovalInstanceRequest {
        approval_code,
        open_id,
        form: payload.get("form").cloned().unwrap_or_else(|| json!([])),
        node_approver_open_id_list: payload.get("node_approver_open_id_list").cloned(),
        uuid_key: payload
            .get("uuid")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
        auto_subscribe: payload
            .get("auto_subscribe")
            .and_then(Value::as_bool)
            .unwrap_or(true),
    };
    match create_approval_instance(&state, &request, project_id, None).await {
        Ok(created) => (StatusCode::CREATED, Json(created)).into_response(),
        Err(detail) => error_response(StatusCode::BAD_REQUEST, detail),
    }
}

async fn http_get_approval_instance(
    State(state): State<Arc<LarkPluginState>>,
    headers: HeaderMap,
    Path(instance_code): Path<String>,
    Query(query): Query<OptionalProjectQuery>,
) -> Response {
    let caller = match require_authenticated_caller(&headers) {
        Ok(context) => context,
        Err((status, message)) => return error_response(status, message),
    };
    let project_id = match resolve_optional_project_for_caller(
        &state,
        &caller,
        query.project_id.as_deref(),
        "REPORTER",
    )
    .await
    {
        Ok(identifier) => identifier,
        Err((status, message)) => return error_response(status, message),
    };
    match get_approval_instance(&state, &instance_code, project_id, None).await {
        Ok(detail) => Json(detail).into_response(),
        Err(detail) => error_response(StatusCode::BAD_REQUEST, detail),
    }
}

async fn http_cancel_approval_instance(
    State(state): State<Arc<LarkPluginState>>,
    headers: HeaderMap,
    Path(instance_code): Path<String>,
    Json(payload): Json<Value>,
) -> Response {
    let caller = match require_authenticated_caller(&headers) {
        Ok(context) => context,
        Err((status, message)) => return error_response(status, message),
    };
    let project_id = parse_optional_i64(payload.get("project_id"));
    if let Some(pid) = project_id {
        if let Err((status, message)) =
            verify_project_role(state.pool.as_ref(), &caller, pid, "REPORTER").await
        {
            return error_response(status, message);
        }
    }
    let approval_code = payload
        .get("approval_code")
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut open_id = payload
        .get("open_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if open_id.is_empty() {
        open_id = resolve_user_open_id(&state, caller.user_id, project_id).await;
    }
    match cancel_approval_instance(&state, approval_code, &instance_code, &open_id, project_id, None)
        .await
    {
        Ok(_) => Json(json!({ "ok": true, "instance_code": instance_code })).into_response(),
        Err(detail) => error_response(StatusCode::BAD_REQUEST, detail),
    }
}

async fn http_operate_approval_task(
    state: Arc<LarkPluginState>,
    headers: HeaderMap,
    action: &str,
    payload: Value,
) -> Response {
    let caller = match require_authenticated_caller(&headers) {
        Ok(context) => context,
        Err((status, message)) => return error_response(status, message),
    };
    let project_id = parse_optional_i64(payload.get("project_id"));
    if let Some(pid) = project_id {
        if let Err((status, message)) =
            verify_project_role(state.pool.as_ref(), &caller, pid, "REPORTER").await
        {
            return error_response(status, message);
        }
    }
    let approval_code = payload
        .get("approval_code")
        .and_then(Value::as_str)
        .unwrap_or("");
    let instance_code = payload
        .get("instance_code")
        .and_then(Value::as_str)
        .unwrap_or("");
    let task_id = payload
        .get("task_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    let comment = payload
        .get("comment")
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut open_id = payload
        .get("open_id")
        .or_else(|| payload.get("user_id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if open_id.is_empty() {
        open_id = resolve_user_open_id(&state, caller.user_id, project_id).await;
    }
    match operate_approval_task(
        &state,
        action,
        approval_code,
        instance_code,
        &open_id,
        task_id,
        comment,
        project_id,
    )
    .await
    {
        Ok(result) => Json(result).into_response(),
        Err(detail) => error_response(StatusCode::BAD_REQUEST, detail),
    }
}

async fn http_approve_approval_task(
    State(state): State<Arc<LarkPluginState>>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Response {
    http_operate_approval_task(state, headers, "approve", payload).await
}

async fn http_reject_approval_task(
    State(state): State<Arc<LarkPluginState>>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Response {
    http_operate_approval_task(state, headers, "reject", payload).await
}

async fn handle_card_callback_global(
    State(state): State<Arc<LarkPluginState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (payload, credentials) =
        match parse_and_verify_http_callback(&state, &headers, &body, None).await {
            Ok(parsed) => parsed,
            Err((status, detail)) => return error_response(status, detail),
        };
    Json(dispatch_feishu_callback_or_event(&state, &payload, &credentials).await).into_response()
}

async fn handle_card_callback_project(
    State(state): State<Arc<LarkPluginState>>,
    headers: HeaderMap,
    Path(project_id): Path<i64>,
    body: Bytes,
) -> Response {
    let (payload, credentials) =
        match parse_and_verify_http_callback(&state, &headers, &body, Some(project_id)).await {
            Ok(parsed) => parsed,
            Err((status, detail)) => return error_response(status, detail),
        };
    Json(dispatch_feishu_callback_or_event(&state, &payload, &credentials).await).into_response()
}

async fn internal_ws_apps(
    State(state): State<Arc<LarkPluginState>>,
    headers: HeaderMap,
) -> Response {
    if !verify_gateway_internal_auth(&state, &headers).await {
        return error_response(
            StatusCode::UNAUTHORIZED,
            "飞书托管网关鉴权令牌无效。".to_string(),
        );
    }
    Json(build_gateway_apps_payload(&state).await).into_response()
}

async fn internal_ws_event(
    State(state): State<Arc<LarkPluginState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !verify_gateway_internal_auth(&state, &headers).await {
        return error_response(
            StatusCode::UNAUTHORIZED,
            "飞书托管网关鉴权令牌无效。".to_string(),
        );
    }
    let envelope: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "网关事件请求体必须是合法 JSON。".to_string(),
            );
        }
    };
    if !envelope.is_object() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "网关事件请求体必须是 JSON 对象。".to_string(),
        );
    }
    let Some(mut payload) = envelope
        .get("payload")
        .filter(|value| value.is_object())
        .cloned()
    else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "网关事件 payload 必须是 JSON 对象。".to_string(),
        );
    };

    let event_type = envelope
        .get("event_type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let app_id = envelope
        .get("app_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or_else(|| {
            headers
                .get("x-feishu-app-id")
                .and_then(|value| value.to_str().ok())
                .map(str::trim)
                .filter(|value| !value.is_empty())
        })
        .unwrap_or("");

    let mut credentials = None;
    if !app_id.is_empty() {
        for candidate in list_long_connection_app_targets(&state).await {
            if candidate.app_id == app_id {
                credentials = Some(candidate);
                break;
            }
        }
    }
    let resolved_credentials = match credentials {
        Some(value) => value,
        None => resolve_effective_credentials(&state, None).await,
    };

    if let Some(encrypt_text) = payload.get("encrypt").and_then(Value::as_str) {
        payload = match decrypt_feishu_payload(encrypt_text, &resolved_credentials.encrypt_key) {
            Ok(plain) => plain,
            Err((status, detail)) => return error_response(status, detail),
        };
    }

    if !resolved_credentials.verification_token.trim().is_empty() {
        let received_token = extract_verification_token(&payload);
        if !received_token.is_empty()
            && !constant_time_equal(
                resolved_credentials.verification_token.trim().as_bytes(),
                received_token.as_bytes(),
            )
        {
            return error_response(
                StatusCode::FORBIDDEN,
                "飞书回调 Verification Token 校验失败。".to_string(),
            );
        }
    }

    if !event_type.is_empty() {
        if let Some(payload_object) = payload.as_object_mut() {
            let header_entry = payload_object
                .entry("header".to_string())
                .or_insert_with(|| json!({}));
            if let Some(header_object) = header_entry.as_object_mut() {
                if header_object
                    .get("event_type")
                    .and_then(Value::as_str)
                    .is_none_or(|value| value.trim().is_empty())
                {
                    header_object.insert("event_type".to_string(), json!(event_type));
                }
            }
        }
    }

    Json(dispatch_feishu_callback_or_event(&state, &payload, &resolved_credentials).await)
        .into_response()
}

async fn execute_send_card(
    state: &LarkPluginState,
    arguments: &Value,
    default_receive_id_type: Option<&str>,
) -> Result<Value, (StatusCode, String)> {
    let project_id = parse_optional_i64(arguments.get("project_id"));
    let credentials = resolve_effective_credentials(state, project_id).await;
    let receive_id_type = arguments
        .get("receive_id_type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or(default_receive_id_type)
        .unwrap_or("chat_id");
    let receive_id = arguments
        .get("receive_id")
        .or_else(|| arguments.get("open_id"))
        .or_else(|| arguments.get("chat_id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let reply_to_message_id = arguments
        .get("reply_to_message_id")
        .or_else(|| arguments.get("parent_message_id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if receive_id.is_empty() && reply_to_message_id.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "缺少 receive_id 或 reply_to_message_id 参数。".to_string(),
        ));
    }

    let card = if let Some(raw_card) = arguments.get("card").filter(|value| value.is_object()) {
        raw_card.clone()
    } else {
        let title = arguments
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("TaskNexus 通知")
            .to_string();
        let content = arguments
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let template = arguments
            .get("template")
            .or_else(|| arguments.get("card_color"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("blue")
            .to_string();
        let raw_links = arguments
            .get("links")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let prepared_links = if raw_links
            .iter()
            .any(|item| item.get("show_qrcode").and_then(Value::as_bool).unwrap_or(false))
        {
            prepare_links_with_feishu_qrcodes(state, &raw_links, &credentials, None).await
        } else {
            raw_links
        };
        build_markdown_card(&MarkdownCardOptions {
            title,
            content,
            template,
            image_key: arguments
                .get("image_key")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string(),
            alt_text: arguments
                .get("alt_text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string(),
            custom_width: parse_optional_i64(arguments.get("custom_width")),
            detail_url: arguments
                .get("detail_url")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string(),
            detail_button_text: arguments
                .get("detail_button_text")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or("查看详情")
                .to_string(),
            subtitle: arguments
                .get("subtitle")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string(),
            status_tag: arguments
                .get("status_tag")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string(),
            status_tag_color: arguments
                .get("status_tag_color")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string(),
            icon_token: arguments
                .get("icon_token")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string(),
            summary: arguments
                .get("summary")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string(),
            tags: arguments.get("tags").and_then(Value::as_array).cloned(),
            fields: arguments.get("fields").and_then(Value::as_array).cloned(),
            extra_content: arguments
                .get("extra_content")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string(),
            links: prepared_links,
            buttons: arguments
                .get("buttons")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            error_summary: arguments
                .get("error_summary")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string(),
            footer_left: arguments
                .get("footer_left")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string(),
            footer_right: arguments
                .get("footer_right")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string(),
            include_detail_button: arguments
                .get("include_detail_button")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            width_mode: arguments
                .get("width_mode")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or("compact")
                .to_string(),
        })
    };

    let uuid_key = arguments.get("uuid_key").and_then(Value::as_str);
    let sent = if !reply_to_message_id.is_empty() {
        let reply_in_thread = arguments
            .get("reply_in_thread")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        reply_interactive_card(
            state,
            &credentials,
            reply_to_message_id,
            &card,
            reply_in_thread,
            uuid_key,
            None,
        )
        .await
    } else {
        send_interactive_card(
            state,
            &credentials,
            receive_id_type,
            receive_id,
            &card,
            uuid_key,
            None,
        )
        .await
    }
    .map_err(|error| (StatusCode::BAD_REQUEST, error))?;

    let message_id = sent
        .get("message_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let urgent_type = arguments
        .get("urgent_type")
        .and_then(Value::as_str)
        .unwrap_or(URGENT_MODE_NONE)
        .trim()
        .to_ascii_lowercase();
    let mut urgent_sent = false;
    if urgent_type != URGENT_MODE_NONE && !message_id.is_empty() {
        let mut target_urgent: Vec<String> = arguments
            .get("urgent_open_ids")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        if target_urgent.is_empty() && receive_id_type == "open_id" && !receive_id.is_empty() {
            target_urgent.push(receive_id.to_string());
        }
        if !target_urgent.is_empty() {
            send_urgent_notification(
                state,
                &credentials,
                &message_id,
                &target_urgent,
                &urgent_type,
                None,
            )
            .await
            .map_err(|error| (StatusCode::BAD_REQUEST, error))?;
            urgent_sent = true;
        }
    }

    Ok(json!({
        "sent": true,
        "message_id": message_id,
        "urgent_sent": urgent_sent
    }))
}

async fn execute_send_file(
    state: &LarkPluginState,
    arguments: &Value,
) -> Result<Value, (StatusCode, String)> {
    let project_id = parse_optional_i64(arguments.get("project_id"));
    let credentials = resolve_effective_credentials(state, project_id).await;
    let receive_id_type = arguments
        .get("receive_id_type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("chat_id");
    let receive_id = arguments
        .get("receive_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if receive_id.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "缺少目标接收方 receive_id。".to_string(),
        ));
    }

    let file_key = if let Some(existing_key) = arguments
        .get("file_key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        existing_key.to_string()
    } else {
        let mut filename = arguments
            .get("filename")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let file_type = arguments
            .get("file_type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let file_bytes = if let Some(encoded) = arguments
            .get("content_base64")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            BASE64_STANDARD.decode(encoded).map_err(|_| {
                (
                    StatusCode::BAD_REQUEST,
                    "content_base64 不是合法的 Base64 数据。".to_string(),
                )
            })?
        } else if let Some(file_path) = arguments
            .get("file_path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            if filename.is_empty() {
                filename = StdPath::new(file_path)
                    .file_name()
                    .and_then(|value| value.to_str())
                    .unwrap_or("attachment.bin")
                    .to_string();
            }
            let metadata = tokio::fs::metadata(file_path).await.map_err(|error| {
                (
                    StatusCode::BAD_REQUEST,
                    format!("读取本地文件元信息失败：{error}"),
                )
            })?;
            if metadata.len() as usize > MAX_FILE_UPLOAD_BYTES {
                return Err((
                    StatusCode::BAD_REQUEST,
                    "飞书 IM 文件上传大小不能超过 30 MB。".to_string(),
                ));
            }
            tokio::fs::read(file_path).await.map_err(|error| {
                (
                    StatusCode::BAD_REQUEST,
                    format!("读取本地文件失败：{error}"),
                )
            })?
        } else {
            arguments
                .get("content_text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .as_bytes()
                .to_vec()
        };
        if filename.is_empty() {
            filename = "report.txt".to_string();
        }
        upload_feishu_file(state, &credentials, file_bytes, &filename, file_type, None)
            .await
            .map_err(|error| (StatusCode::BAD_REQUEST, error))?
    };

    let sent = send_file_message(state, &credentials, receive_id_type, receive_id, &file_key, None)
        .await
        .map_err(|error| (StatusCode::BAD_REQUEST, error))?;
    Ok(json!({
        "sent": true,
        "file_key": file_key,
        "message_id": sent.get("message_id").and_then(Value::as_str).unwrap_or("").trim()
    }))
}

async fn execute_create_approval(
    state: &LarkPluginState,
    arguments: &Value,
    caller_user_id: Option<i64>,
) -> Result<Value, (StatusCode, String)> {
    let project_id = parse_optional_i64(arguments.get("project_id"));
    let approval_code = arguments
        .get("approval_code")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let mut open_id = arguments
        .get("open_id")
        .or_else(|| arguments.get("applicant_id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if open_id.is_empty() {
        if let Some(uid) = caller_user_id {
            open_id = resolve_user_open_id(state, uid, project_id).await;
        }
    }
    let request = CreateApprovalInstanceRequest {
        approval_code,
        open_id,
        form: arguments.get("form").cloned().unwrap_or_else(|| json!([])),
        node_approver_open_id_list: arguments.get("node_approver_open_id_list").cloned(),
        uuid_key: arguments
            .get("uuid")
            .or_else(|| arguments.get("uuid_key"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
        auto_subscribe: arguments
            .get("auto_subscribe")
            .and_then(Value::as_bool)
            .unwrap_or(true),
    };
    create_approval_instance(state, &request, project_id, None)
        .await
        .map_err(|error| (StatusCode::BAD_REQUEST, error))
}

async fn list_merged_users_for_mcp(
    state: &LarkPluginState,
    project_id: Option<i64>,
    keyword: &str,
) -> Value {
    let credentials = resolve_effective_credentials(state, project_id).await;
    let mut users_by_open_id: HashMap<String, Value> = HashMap::new();

    if let Some(pool) = &state.pool {
        let rows = sqlx::query(
            "SELECT e.external_id AS open_id, COALESCE(e.display_name, '') AS display_name,
                    COALESCE(u.first_name, '') AS first_name, u.username
             FROM public.users_externaluseridentity e
             JOIN public.users_user u ON u.id = e.user_id
             WHERE e.provider = $1 AND e.scope = $2 AND e.external_id <> ''",
        )
        .bind(PLUGIN_ID)
        .bind(&credentials.identity_scope)
        .fetch_all(pool)
        .await
        .unwrap_or_default();
        for row in rows {
            let open_id: String = row.try_get("open_id").unwrap_or_default();
            let display_name: String = row.try_get("display_name").unwrap_or_default();
            let first_name: String = row.try_get("first_name").unwrap_or_default();
            let username: String = row.try_get("username").unwrap_or_default();
            let name = if !display_name.trim().is_empty() {
                display_name.trim().to_string()
            } else if !first_name.trim().is_empty() {
                first_name.trim().to_string()
            } else {
                username.clone()
            };
            if !open_id.trim().is_empty() {
                users_by_open_id.insert(
                    open_id.clone(),
                    json!({
                        "open_id": open_id,
                        "name": name,
                        "username": username,
                        "source": "bound"
                    }),
                );
            }
        }
    } else {
        for entry in state.bindings.iter() {
            let record = entry.value();
            let open_id = record
                .get("open_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if open_id.is_empty() {
                continue;
            }
            let username = record
                .get("username")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let name = record
                .get("feishu_name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or(if username.is_empty() { open_id } else { username });
            users_by_open_id.insert(
                open_id.to_string(),
                json!({
                    "open_id": open_id,
                    "name": name,
                    "username": username,
                    "source": "bound"
                }),
            );
        }
    }

    let visible = fetch_visible_users_payload(state, &credentials, false).await;
    if let Some(items) = visible.get("users").and_then(Value::as_array) {
        for item in items {
            let open_id = item
                .get("open_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if open_id.is_empty() || users_by_open_id.contains_key(open_id) {
                continue;
            }
            let name = item
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(open_id)
                .trim();
            users_by_open_id.insert(
                open_id.to_string(),
                json!({
                    "open_id": open_id,
                    "name": name,
                    "username": "",
                    "source": "directory"
                }),
            );
        }
    }

    let needle = keyword.trim().to_lowercase();
    let mut items: Vec<Value> = users_by_open_id
        .into_values()
        .filter(|item| {
            if needle.is_empty() {
                return true;
            }
            item.get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_lowercase()
                .contains(&needle)
                || item
                    .get("open_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_lowercase()
                    .contains(&needle)
                || item
                    .get("username")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_lowercase()
                    .contains(&needle)
        })
        .collect();
    items.sort_by(|left, right| {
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
    json!({ "users": items })
}

async fn internal_execute_component(
    State(state): State<Arc<LarkPluginState>>,
    headers: HeaderMap,
    Path(component_code): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let inputs = body.get("inputs").cloned().unwrap_or_else(|| json!({}));
    let caller_user_id = caller_user_id_optional(&headers);
    let result = match component_code.as_str() {
        "feishu_send_card" => execute_send_card(&state, &inputs, None).await,
        "feishu_send_file" => execute_send_file(&state, &inputs).await,
        "feishu_create_approval" => execute_create_approval(&state, &inputs, caller_user_id).await,
        other => {
            return error_response(StatusCode::NOT_FOUND, format!("未知飞书组件：{other}"));
        }
    };
    match result {
        Ok(outputs) => Json(json!({ "outputs": outputs })).into_response(),
        Err((status, detail)) => error_response(status, detail),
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
    let caller_user_id = caller_user_id_optional(&headers);
    if let (Some(pid), Ok(caller)) = (project_id, require_authenticated_caller(&headers)) {
        if let Err((status, message)) =
            verify_project_role(state.pool.as_ref(), &caller, pid, "REPORTER").await
        {
            return error_response(status, message);
        }
    }

    match tool_name.as_str() {
        "feishu_get_status" => {
            Json(fetch_worker_status_payload(&state, project_id).await).into_response()
        }
        "feishu_list_chats" => {
            let credentials = resolve_effective_credentials(&state, project_id).await;
            let keyword = arguments.get("keyword").and_then(Value::as_str).unwrap_or("");
            Json(fetch_visible_chats_payload(&state, &credentials, keyword, false).await)
                .into_response()
        }
        "feishu_list_users" => {
            let keyword = arguments.get("keyword").and_then(Value::as_str).unwrap_or("");
            Json(list_merged_users_for_mcp(&state, project_id, keyword).await).into_response()
        }
        "feishu_send_card" => match execute_send_card(&state, &arguments, None).await {
            Ok(result) => Json(result).into_response(),
            Err((status, detail)) => error_response(status, detail),
        },
        "feishu_send_file" => match execute_send_file(&state, &arguments).await {
            Ok(result) => Json(result).into_response(),
            Err((status, detail)) => error_response(status, detail),
        },
        "feishu_create_approval" => {
            match execute_create_approval(&state, &arguments, caller_user_id).await {
                Ok(result) => Json(result).into_response(),
                Err((status, detail)) => error_response(status, detail),
            }
        }
        "feishu_get_approval" => {
            let instance_code = arguments
                .get("instance_code")
                .and_then(Value::as_str)
                .unwrap_or("");
            match get_approval_instance(&state, instance_code, project_id, None).await {
                Ok(result) => Json(result).into_response(),
                Err(detail) => error_response(StatusCode::BAD_REQUEST, detail),
            }
        }
        other => error_response(
            StatusCode::NOT_FOUND,
            format!("未知飞书 MCP 工具：{other}"),
        ),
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
    let project_id = parse_optional_i64(payload.get("project_id").or_else(|| payload.get("project")));
    let user_id =
        parse_optional_i64(payload.get("user_id")).or_else(|| caller_user_id_optional(&headers));

    match (service_name.as_str(), method) {
        ("feishu.docs", "list_wiki_spaces") => {
            match list_wiki_spaces(&state, project_id, user_id).await {
                Ok(result) => Json(result).into_response(),
                Err(detail) => error_response(StatusCode::BAD_REQUEST, detail),
            }
        }
        ("feishu.docs", "list_wiki_children") => {
            let space_id = payload
                .get("space_id")
                .and_then(Value::as_str)
                .unwrap_or("");
            let parent_node_token = payload
                .get("parent_node_token")
                .and_then(Value::as_str)
                .unwrap_or("");
            match list_wiki_children(&state, project_id, user_id, space_id, parent_node_token).await
            {
                Ok(result) => Json(result).into_response(),
                Err(detail) => error_response(StatusCode::BAD_REQUEST, detail),
            }
        }
        ("feishu.docs", "fetch_document_content") => {
            let reference = payload
                .get("document_url_or_token")
                .or_else(|| payload.get("url_or_token"))
                .or_else(|| payload.get("document_id"))
                .or_else(|| payload.get("token"))
                .and_then(Value::as_str)
                .unwrap_or("");
            match fetch_document_content(&state, project_id, user_id, reference).await {
                Ok(result) => Json(result).into_response(),
                Err(detail) => error_response(StatusCode::BAD_REQUEST, detail),
            }
        }
        ("feishu.docs", "get_document_raw_content") => {
            let reference = payload
                .get("document_id")
                .or_else(|| payload.get("document_url_or_token"))
                .or_else(|| payload.get("token"))
                .and_then(Value::as_str)
                .unwrap_or("");
            match get_document_raw_content(&state, project_id, user_id, reference).await {
                Ok(result) => Json(result).into_response(),
                Err(detail) => error_response(StatusCode::BAD_REQUEST, detail),
            }
        }
        ("feishu.docs", "get_document_blocks") => {
            let reference = payload
                .get("document_id")
                .or_else(|| payload.get("document_url_or_token"))
                .or_else(|| payload.get("token"))
                .and_then(Value::as_str)
                .unwrap_or("");
            match get_document_blocks(&state, project_id, user_id, reference).await {
                Ok(result) => Json(result).into_response(),
                Err(detail) => error_response(StatusCode::BAD_REQUEST, detail),
            }
        }

        ("feishu.messaging", "build_markdown_card") => {
            let options = MarkdownCardOptions {
                title: payload
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("TaskNexus 通知")
                    .to_string(),
                content: payload
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                template: payload
                    .get("template")
                    .or_else(|| payload.get("card_color"))
                    .and_then(Value::as_str)
                    .unwrap_or("blue")
                    .to_string(),
                image_key: payload
                    .get("image_key")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                alt_text: payload
                    .get("alt_text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                custom_width: parse_optional_i64(payload.get("custom_width")),
                detail_url: payload
                    .get("detail_url")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                detail_button_text: payload
                    .get("detail_button_text")
                    .and_then(Value::as_str)
                    .unwrap_or("查看详情")
                    .to_string(),
                subtitle: payload
                    .get("subtitle")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                status_tag: payload
                    .get("status_tag")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                status_tag_color: payload
                    .get("status_tag_color")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                icon_token: payload
                    .get("icon_token")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                summary: payload
                    .get("summary")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                tags: payload.get("tags").and_then(Value::as_array).cloned(),
                fields: payload.get("fields").and_then(Value::as_array).cloned(),
                extra_content: payload
                    .get("extra_content")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                links: payload
                    .get("links")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default(),
                buttons: payload
                    .get("buttons")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default(),
                error_summary: payload
                    .get("error_summary")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                footer_left: payload
                    .get("footer_left")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                footer_right: payload
                    .get("footer_right")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                include_detail_button: payload
                    .get("include_detail_button")
                    .and_then(Value::as_bool)
                    .unwrap_or(true),
                width_mode: payload
                    .get("width_mode")
                    .and_then(Value::as_str)
                    .unwrap_or("compact")
                    .to_string(),
            };
            Json(build_markdown_card(&options)).into_response()
        }
        ("feishu.messaging", "send_card" | "send_interactive_card") => {
            match execute_send_card(&state, &payload, None).await {
                Ok(result) => Json(result).into_response(),
                Err((status, detail)) => error_response(status, detail),
            }
        }
        ("feishu.messaging", "send_user_card") => {
            match execute_send_card(&state, &payload, Some("open_id")).await {
                Ok(result) => Json(result).into_response(),
                Err((status, detail)) => error_response(status, detail),
            }
        }
        ("feishu.messaging", "send_chat_card") => {
            match execute_send_card(&state, &payload, Some("chat_id")).await {
                Ok(result) => Json(result).into_response(),
                Err((status, detail)) => error_response(status, detail),
            }
        }
        ("feishu.messaging", "reply_card" | "reply_interactive_card") => {
            match execute_send_card(&state, &payload, None).await {
                Ok(result) => Json(result).into_response(),
                Err((status, detail)) => error_response(status, detail),
            }
        }
        ("feishu.messaging", "send_text") => {
            let credentials = resolve_effective_credentials(&state, project_id).await;
            let receive_id_type = payload
                .get("receive_id_type")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or("chat_id");
            let receive_id = payload
                .get("receive_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let text = payload
                .get("text")
                .or_else(|| payload.get("content"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if receive_id.is_empty() {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "缺少目标接收方 receive_id。".to_string(),
                );
            }
            match send_text_message(&state, &credentials, receive_id_type, receive_id, text).await {
                Ok(sent) => Json(json!({
                    "ok": true,
                    "message_id": sent.get("message_id").and_then(Value::as_str).unwrap_or("").trim()
                }))
                .into_response(),
                Err(detail) => error_response(StatusCode::BAD_REQUEST, detail),
            }
        }
        ("feishu.messaging", "upload_file") => {
            let credentials = resolve_effective_credentials(&state, project_id).await;
            let filename = payload
                .get("filename")
                .and_then(Value::as_str)
                .unwrap_or("attachment.bin");
            let file_type = payload
                .get("file_type")
                .and_then(Value::as_str)
                .unwrap_or("");
            let file_bytes = if let Some(encoded) = payload
                .get("content_base64")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                match BASE64_STANDARD.decode(encoded) {
                    Ok(bytes) => bytes,
                    Err(_) => {
                        return error_response(
                            StatusCode::BAD_REQUEST,
                            "content_base64 不是合法的 Base64 数据。".to_string(),
                        );
                    }
                }
            } else {
                payload
                    .get("content_text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .as_bytes()
                    .to_vec()
            };
            match upload_feishu_file(&state, &credentials, file_bytes, filename, file_type, None)
                .await
            {
                Ok(file_key) => Json(json!({ "file_key": file_key })).into_response(),
                Err(detail) => error_response(StatusCode::BAD_REQUEST, detail),
            }
        }
        ("feishu.messaging", "send_file" | "send_file_message") => {
            match execute_send_file(&state, &payload).await {
                Ok(result) => Json(result).into_response(),
                Err((status, detail)) => error_response(status, detail),
            }
        }
        ("feishu.messaging", "upload_image") => {
            let credentials = resolve_effective_credentials(&state, project_id).await;
            let filename = payload
                .get("filename")
                .and_then(Value::as_str)
                .unwrap_or("image.png");
            let image_type = payload
                .get("image_type")
                .and_then(Value::as_str)
                .unwrap_or("message");
            let encoded = payload
                .get("image_base64")
                .or_else(|| payload.get("content_base64"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let image_bytes = match BASE64_STANDARD.decode(encoded) {
                Ok(bytes) => bytes,
                Err(_) => {
                    return error_response(
                        StatusCode::BAD_REQUEST,
                        "image_base64 不是合法的 Base64 数据。".to_string(),
                    );
                }
            };
            match upload_feishu_image(&state, &credentials, image_bytes, filename, image_type, None)
                .await
            {
                Ok(image_key) => Json(json!({ "image_key": image_key })).into_response(),
                Err(detail) => error_response(StatusCode::BAD_REQUEST, detail),
            }
        }
        ("feishu.messaging", "send_image_message") => {
            let credentials = resolve_effective_credentials(&state, project_id).await;
            let receive_id_type = payload
                .get("receive_id_type")
                .and_then(Value::as_str)
                .unwrap_or("chat_id");
            let receive_id = payload
                .get("receive_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let image_key = payload
                .get("image_key")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if receive_id.is_empty() || image_key.is_empty() {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "缺少 receive_id 或 image_key 参数。".to_string(),
                );
            }
            match send_image_message(
                &state,
                &credentials,
                receive_id_type,
                receive_id,
                image_key,
                None,
            )
            .await
            {
                Ok(sent) => Json(sent).into_response(),
                Err(detail) => error_response(StatusCode::BAD_REQUEST, detail),
            }
        }
        ("feishu.messaging", "send_webhook_card" | "send_custom_webhook_card") => {
            let webhook_url = payload
                .get("webhook_url")
                .and_then(Value::as_str)
                .unwrap_or("");
            let webhook_secret = payload
                .get("webhook_secret")
                .and_then(Value::as_str)
                .unwrap_or("");
            let card = payload.get("card").cloned().unwrap_or_else(|| {
                build_markdown_card(&MarkdownCardOptions::simple(
                    payload
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or("TaskNexus 通知")
                        .to_string(),
                    payload
                        .get("content")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    payload
                        .get("template")
                        .or_else(|| payload.get("card_color"))
                        .and_then(Value::as_str)
                        .unwrap_or("blue")
                        .to_string(),
                    payload
                        .get("detail_url")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                ))
            });
            match send_custom_webhook_card(&state, webhook_url, &card, webhook_secret).await {
                Ok(data) => Json(data).into_response(),
                Err(detail) => error_response(StatusCode::BAD_REQUEST, detail),
            }
        }
        ("feishu.messaging", "send_urgent" | "send_urgent_notification") => {
            let credentials = resolve_effective_credentials(&state, project_id).await;
            let message_id = payload
                .get("message_id")
                .and_then(Value::as_str)
                .unwrap_or("");
            let urgent_type = payload
                .get("urgent_type")
                .and_then(Value::as_str)
                .unwrap_or("app");
            let open_ids: Vec<String> = payload
                .get("open_ids")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            match send_urgent_notification(
                &state,
                &credentials,
                message_id,
                &open_ids,
                urgent_type,
                None,
            )
            .await
            {
                Ok(data) => Json(data).into_response(),
                Err(detail) => error_response(StatusCode::BAD_REQUEST, detail),
            }
        }
        ("feishu.messaging", "list_chats") => {
            let credentials = resolve_effective_credentials(&state, project_id).await;
            let keyword = payload.get("keyword").and_then(Value::as_str).unwrap_or("");
            let force_refresh = payload
                .get("force_refresh")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            Json(fetch_visible_chats_payload(&state, &credentials, keyword, force_refresh).await)
                .into_response()
        }
        ("feishu.messaging", "list_visible_users" | "list_users") => {
            let credentials = resolve_effective_credentials(&state, project_id).await;
            let force_refresh = payload
                .get("force_refresh")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            Json(fetch_visible_users_payload(&state, &credentials, force_refresh).await)
                .into_response()
        }
        ("feishu.messaging", "resolve_open_ids_by_emails") => {
            let credentials = resolve_effective_credentials(&state, project_id).await;
            let emails: Vec<String> = payload
                .get("emails")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let matched = resolve_open_ids_by_emails(&state, &credentials, &emails).await;
            Json(json!(matched)).into_response()
        }

        ("feishu.oauth", "get_user_credentials") => {
            let Some(uid) = user_id else {
                return error_response(StatusCode::BAD_REQUEST, "缺少 user_id 参数。".to_string());
            };
            match get_feishu_user_credentials(&state, uid, project_id).await {
                Ok(credentials) => Json(json!({
                    "open_id": credentials.open_id,
                    "union_id": credentials.union_id,
                    "name": credentials.name,
                    "access_token": credentials.access_token,
                    "token_type": credentials.token_type,
                    "scope": credentials.scope,
                    "expires_at": credentials.expires_at.map(|timestamp| timestamp.to_rfc3339()),
                    "domain": credentials.domain,
                    "open_base_url": credentials.open_base_url
                }))
                .into_response(),
                Err((status, detail)) => error_response(status, detail),
            }
        }
        ("feishu.oauth", "resolve_user_open_id") => {
            let Some(uid) = user_id else {
                return error_response(StatusCode::BAD_REQUEST, "缺少 user_id 参数。".to_string());
            };
            let open_id = resolve_user_open_id(&state, uid, project_id).await;
            Json(json!({ "open_id": open_id })).into_response()
        }
        ("feishu.oauth", "get_user_avatar_status") => {
            let Some(uid) = user_id else {
                return error_response(StatusCode::BAD_REQUEST, "缺少 user_id 参数。".to_string());
            };
            Json(get_feishu_avatar_status_payload(&state, uid).await).into_response()
        }
        ("feishu.oauth", "fetch_user_avatar") => {
            let Some(uid) = user_id else {
                return error_response(StatusCode::BAD_REQUEST, "缺少 user_id 参数。".to_string());
            };
            let refresh = payload
                .get("refresh")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            match fetch_feishu_user_avatar_payload(&state, uid, refresh).await {
                Ok(result) => Json(result).into_response(),
                Err((status, detail)) => error_response(status, detail),
            }
        }
        ("feishu.oauth", "list_accounts") => list_accounts(State(state), headers).await,

        ("feishu.approval", "get_definition") => {
            let approval_code = payload
                .get("approval_code")
                .and_then(Value::as_str)
                .unwrap_or("");
            match get_approval_definition(&state, approval_code, project_id, None).await {
                Ok(result) => Json(result).into_response(),
                Err(detail) => error_response(StatusCode::BAD_REQUEST, detail),
            }
        }
        ("feishu.approval", "create_approval" | "create_instance") => {
            match execute_create_approval(&state, &payload, user_id).await {
                Ok(result) => Json(result).into_response(),
                Err((status, detail)) => error_response(status, detail),
            }
        }
        ("feishu.approval", "get_approval" | "get_instance") => {
            let instance_code = payload
                .get("instance_code")
                .and_then(Value::as_str)
                .unwrap_or("");
            match get_approval_instance(&state, instance_code, project_id, None).await {
                Ok(result) => Json(result).into_response(),
                Err(detail) => error_response(StatusCode::BAD_REQUEST, detail),
            }
        }
        ("feishu.approval", "cancel_instance") => {
            let approval_code = payload
                .get("approval_code")
                .and_then(Value::as_str)
                .unwrap_or("");
            let instance_code = payload
                .get("instance_code")
                .and_then(Value::as_str)
                .unwrap_or("");
            let open_id = payload
                .get("open_id")
                .and_then(Value::as_str)
                .unwrap_or("");
            match cancel_approval_instance(
                &state,
                approval_code,
                instance_code,
                open_id,
                project_id,
                None,
            )
            .await
            {
                Ok(cancelled) => Json(json!({ "ok": cancelled })).into_response(),
                Err(detail) => error_response(StatusCode::BAD_REQUEST, detail),
            }
        }
        ("feishu.approval", "approve_task") => {
            let approval_code = payload
                .get("approval_code")
                .and_then(Value::as_str)
                .unwrap_or("");
            let instance_code = payload
                .get("instance_code")
                .and_then(Value::as_str)
                .unwrap_or("");
            let open_id = payload
                .get("open_id")
                .or_else(|| payload.get("user_id"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let task_id = payload
                .get("task_id")
                .and_then(Value::as_str)
                .unwrap_or("");
            let comment = payload
                .get("comment")
                .and_then(Value::as_str)
                .unwrap_or("");
            match operate_approval_task(
                &state,
                "approve",
                approval_code,
                instance_code,
                open_id,
                task_id,
                comment,
                project_id,
            )
            .await
            {
                Ok(result) => Json(result).into_response(),
                Err(detail) => error_response(StatusCode::BAD_REQUEST, detail),
            }
        }
        ("feishu.approval", "reject_task") => {
            let approval_code = payload
                .get("approval_code")
                .and_then(Value::as_str)
                .unwrap_or("");
            let instance_code = payload
                .get("instance_code")
                .and_then(Value::as_str)
                .unwrap_or("");
            let open_id = payload
                .get("open_id")
                .or_else(|| payload.get("user_id"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let task_id = payload
                .get("task_id")
                .and_then(Value::as_str)
                .unwrap_or("");
            let comment = payload
                .get("comment")
                .and_then(Value::as_str)
                .unwrap_or("");
            match operate_approval_task(
                &state,
                "reject",
                approval_code,
                instance_code,
                open_id,
                task_id,
                comment,
                project_id,
            )
            .await
            {
                Ok(result) => Json(result).into_response(),
                Err(detail) => error_response(StatusCode::BAD_REQUEST, detail),
            }
        }
        _ => error_response(
            StatusCode::NOT_FOUND,
            format!("未知飞书跨插件服务调用：{service_name}.{method}"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::Aes256;
    use aes::cipher::{BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
    use axum::body::Body;
    use axum::http::Request;
    use axum::routing::{patch, put};
    use sha2::{Digest, Sha256};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tower::ServiceExt;

    type Aes256CbcEncryptor = cbc::Encryptor<Aes256>;

    async fn spawn_mock_server(router: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        format!("http://{address}")
    }

    async fn read_json_body(response: Response) -> Value {
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    fn encrypt_feishu_test_payload(payload: &Value, encrypt_key: &str) -> String {
        let key_digest = Sha256::digest(encrypt_key.as_bytes());
        let initialization_vector = *b"0123456789abcdef";
        let plaintext = serde_json::to_vec(payload).unwrap();
        let ciphertext =
            Aes256CbcEncryptor::new(&key_digest.into(), &initialization_vector.into())
                .encrypt_padded_vec_mut::<Pkcs7>(&plaintext);
        let mut combined = Vec::with_capacity(16 + ciphertext.len());
        combined.extend_from_slice(&initialization_vector);
        combined.extend_from_slice(&ciphertext);
        BASE64_STANDARD.encode(combined)
    }

    fn compute_feishu_signature(
        timestamp: &str,
        nonce: &str,
        encrypt_key: &str,
        raw_body: &[u8],
    ) -> String {
        let mut hasher = Sha256::new();
        hasher.update(timestamp.as_bytes());
        hasher.update(nonce.as_bytes());
        hasher.update(encrypt_key.as_bytes());
        hasher.update(raw_body);
        hex::encode(hasher.finalize())
    }

    #[test]
    fn builds_valid_feishu_card_v2_and_decodes_utf8_username() {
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
        assert_eq!(
            security::percent_decode_header_value("%E5%BC%A0%E4%B8%89"),
            "张三"
        );
        let qr_png = feishu_api::generate_qrcode_png_bytes("https://example.com/app.apk", 8, 2)
            .unwrap();
        assert_eq!(&qr_png[..8], b"\x89PNG\r\n\x1a\n");
    }

    #[test]
    fn verifies_aes_256_cbc_decryption_and_signature_anti_replay() {
        let encrypt_key = "my-secret-encrypt-key";
        let original = json!({
            "challenge": "challenge_123",
            "token": "tok_abc",
            "type": "url_verification"
        });
        let encrypted = encrypt_feishu_test_payload(&original, encrypt_key);
        let decrypted = security::decrypt_feishu_payload(&encrypted, encrypt_key).unwrap();
        assert_eq!(decrypted, original);
        assert!(security::decrypt_feishu_payload(&encrypted, "wrong-key").is_err());

        let timestamp = Utc::now().timestamp().to_string();
        let nonce = "nonce-123";
        let raw_body = json!({ "encrypt": encrypted }).to_string();
        let valid_signature =
            compute_feishu_signature(&timestamp, nonce, encrypt_key, raw_body.as_bytes());
        assert!(security::verify_feishu_signature(
            &timestamp,
            nonce,
            encrypt_key,
            raw_body.as_bytes(),
            &valid_signature,
            300
        ));
        assert!(!security::verify_feishu_signature(
            &timestamp,
            nonce,
            encrypt_key,
            raw_body.as_bytes(),
            "bad-sig",
            300
        ));
        let expired_timestamp = (Utc::now().timestamp() - 600).to_string();
        let expired_signature = compute_feishu_signature(
            &expired_timestamp,
            nonce,
            encrypt_key,
            raw_body.as_bytes(),
        );
        assert!(!security::verify_feishu_signature(
            &expired_timestamp,
            nonce,
            encrypt_key,
            raw_body.as_bytes(),
            &expired_signature,
            300
        ));
    }

    #[tokio::test]
    async fn enforces_ws_apps_auth_fail_closed_and_string_config_version() {
        let mock_host = Router::new().route(
            "/_internal/host/plugins/feishu/config",
            get(|| async {
                Json(json!({
                    "config": {
                        "domain": "feishu",
                        "app_id": "cli_gw_app",
                        "callback_mode": "long_connection"
                    },
                    "secrets": {
                        "app_secret": "top-secret-value"
                    }
                }))
            }),
        );
        let host_url = spawn_mock_server(mock_host).await;

        let unset_state = Arc::new(LarkPluginState::with_pg(
            None,
            host_url.clone(),
            "jwt-secret".to_string(),
            None,
            String::new(),
        ));
        let unset_service = build_service(unset_state);
        let anon_response = unset_service
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/feishu/internal/ws-apps/")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(anon_response.status(), StatusCode::UNAUTHORIZED);

        let secured_state = Arc::new(LarkPluginState::with_pg(
            None,
            host_url,
            "jwt-secret".to_string(),
            None,
            "gw-secret-token".to_string(),
        ));
        let secured_service = build_service(secured_state);

        let bad_token = secured_service
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/feishu/internal/ws-apps/")
                    .header("authorization", "Bearer wrong-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad_token.status(), StatusCode::UNAUTHORIZED);

        let ok_response = secured_service
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/feishu/internal/ws-apps/")
                    .header("authorization", "Bearer gw-secret-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ok_response.status(), StatusCode::OK);
        let body = read_json_body(ok_response).await;
        assert!(body["config_version"].is_string());
        assert_eq!(body["primary_app_id"], json!("cli_gw_app"));
        assert_eq!(body["apps"][0]["app_secret"], json!("top-secret-value"));

        let unauth_event = secured_service
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/feishu/internal/ws-event/")
                    .header("content-type", "application/json")
                    .body(Body::from(json!({ "event_type": "x", "payload": {} }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauth_event.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn splits_masks_and_pushes_gateway_on_global_and_project_config_handlers() {
        let gateway_push_hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = gateway_push_hits.clone();
        let mock_gateway = Router::new().route(
            "/internal/apps",
            put(move |Json(payload): Json<Value>| {
                let counter = hits_clone.clone();
                async move {
                    assert!(payload["config_version"].is_string());
                    assert!(!payload["config_version"].as_str().unwrap().is_empty());
                    counter.fetch_add(1, Ordering::SeqCst);
                    Json(json!({ "synced": 1 }))
                }
            }),
        );
        let gateway_url = spawn_mock_server(mock_gateway).await;
        let gateway_url_for_host = gateway_url.clone();

        let mock_host = Router::new()
            .route(
                "/_internal/host/crypto/encrypt",
                post(|Json(body): Json<Value>| async move {
                    let plain = body["plaintext"].as_str().unwrap();
                    Json(json!({ "ciphertext": format!("enc:{plain}") }))
                }),
            )
            .route(
                "/_internal/host/crypto/decrypt",
                post(|Json(body): Json<Value>| async move {
                    let cipher = body["ciphertext"].as_str().unwrap();
                    let plain = cipher.strip_prefix("enc:").unwrap_or(cipher);
                    Json(json!({ "plaintext": plain }))
                }),
            )
            .route(
                "/_internal/host/managed-services/feishu/gateway",
                get(move || {
                    let url = gateway_url_for_host.clone();
                    async move {
                        Json(json!({
                            "endpoint_url": url,
                            "auth_token": "enc:gw-tok",
                            "status": "READY"
                        }))
                    }
                }),
            );
        let host_url = spawn_mock_server(mock_host).await;
        let state = Arc::new(LarkPluginState::with_pg(
            None,
            host_url,
            "jwt-secret".to_string(),
            None,
            "gw-tok".to_string(),
        ));
        let service = build_service(state);

        let split_res = service
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/_internal/config/global/validate_and_split")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "raw_config": {
                                "domain": "lark",
                                "app_id": "cli_global",
                                "app_secret": "super-secret-value-123",
                                "verification_token": "verify-tok-999",
                                "encrypt_key": "encrypt-key-888",
                                "redirect_uri": "https://example.com/feishu-callback"
                            },
                            "existing_config": {},
                            "existing_secrets": {}
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(split_res.status(), StatusCode::OK);
        let split_json = read_json_body(split_res).await;
        assert!(split_json["config"].get("app_secret").is_none());
        assert_eq!(
            split_json["secrets"]["app_secret_encrypted"],
            json!("enc:super-secret-value-123")
        );
        assert_eq!(
            split_json["secrets"]["verification_token_encrypted"],
            json!("enc:verify-tok-999")
        );
        assert_eq!(
            split_json["secrets"]["encrypt_key_encrypted"],
            json!("enc:encrypt-key-888")
        );

        let serialize_res = service
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/_internal/config/global/serialize")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "config": split_json["config"],
                            "secrets": split_json["secrets"]
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(serialize_res.status(), StatusCode::OK);
        let serialized = read_json_body(serialize_res).await;
        assert_eq!(serialized["config"]["app_secret"], json!("super-***"));
        assert_eq!(serialized["config"]["has_app_secret"], json!(true));
        assert_eq!(serialized["config"]["has_verification_token"], json!(true));
        assert_eq!(serialized["config"]["has_encrypt_key"], json!(true));

        let proj_split = service
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/_internal/config/project/validate_and_split")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "raw_config": {
                                "override_credentials": true,
                                "app_id": "cli_proj",
                                "app_secret": "proj-secret-456",
                                "webhook_enabled": true,
                                "webhook_url": "https://open.feishu.cn/open-apis/bot/v2/hook/abc",
                                "webhook_secret": "hook-secret-777"
                            },
                            "existing_config": {},
                            "existing_secrets": {}
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(proj_split.status(), StatusCode::OK);
        let proj_json = read_json_body(proj_split).await;
        assert!(proj_json["config"].get("webhook_secret").is_none());
        assert_eq!(
            proj_json["secrets"]["webhook_secret_encrypted"],
            json!("enc:hook-secret-777")
        );

        let proj_ser = service
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/_internal/config/project/serialize")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "config": proj_json["config"],
                            "secrets": proj_json["secrets"]
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(proj_ser.status(), StatusCode::OK);
        let proj_ser_json = read_json_body(proj_ser).await;
        assert_eq!(proj_ser_json["config"]["webhook_secret"], json!("hook-s***"));
        assert_eq!(proj_ser_json["config"]["has_webhook_secret"], json!(true));

        let after_save = service
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/_internal/config/global/after_save")
                    .header("content-type", "application/json")
                    .body(Body::from(json!({}).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(after_save.status(), StatusCode::OK);
        assert_eq!(gateway_push_hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn verifies_http_callback_decryption_signature_and_health_version() {
        let encrypt_key = "enc_key_cb_test";
        let verify_token = "verify_tok_cb_test";
        let mock_host = Router::new().route(
            "/_internal/host/plugins/feishu/config",
            get(move || async move {
                Json(json!({
                    "config": {
                        "domain": "feishu",
                        "app_id": "cli_cb_app",
                        "redirect_uri": "https://wf.example.com/feishu-callback"
                    },
                    "secrets": {
                        "app_secret": "sec_cb",
                        "encrypt_key": encrypt_key,
                        "verification_token": verify_token
                    }
                }))
            }),
        );
        let host_url = spawn_mock_server(mock_host).await;
        let state = Arc::new(LarkPluginState::with_pg(
            None,
            host_url,
            "jwt-secret".to_string(),
            None,
            String::new(),
        ));
        let service = build_service(state);

        let health = service
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/_internal/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let health_json = read_json_body(health).await;
        assert_eq!(health_json["version"], json!(env!("CARGO_PKG_VERSION")));

        let inner = json!({
            "type": "url_verification",
            "challenge": "chal_xyz_789",
            "token": verify_token
        });
        let encrypted_body = json!({
            "encrypt": encrypt_feishu_test_payload(&inner, encrypt_key)
        })
        .to_string();
        let timestamp = Utc::now().timestamp().to_string();
        let nonce = "n-1001";
        let valid_signature =
            compute_feishu_signature(&timestamp, nonce, encrypt_key, encrypted_body.as_bytes());

        let bad_sig_res = service
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/feishu/card-callback/")
                    .header("content-type", "application/json")
                    .header("x-lark-request-timestamp", &timestamp)
                    .header("x-lark-request-nonce", nonce)
                    .header("x-lark-signature", "invalid-signature")
                    .body(Body::from(encrypted_body.clone()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad_sig_res.status(), StatusCode::FORBIDDEN);

        let ok_res = service
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/feishu/card-callback/")
                    .header("content-type", "application/json")
                    .header("x-lark-request-timestamp", &timestamp)
                    .header("x-lark-request-nonce", nonce)
                    .header("x-lark-signature", &valid_signature)
                    .body(Body::from(encrypted_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ok_res.status(), StatusCode::OK);
        assert_eq!(
            read_json_body(ok_res).await,
            json!({ "challenge": "chal_xyz_789" })
        );
    }

    #[tokio::test]
    async fn enforces_fail_closed_auth_rbac_and_30mb_file_guard() {
        let state = Arc::new(LarkPluginState::with_pg(
            None,
            "http://127.0.0.1:9".to_string(),
            "jwt-secret".to_string(),
            None,
            String::new(),
        ));
        let service = build_service(state);

        for (method, uri) in [
            ("GET", "/api/feishu/worker-status/"),
            ("GET", "/api/feishu/bound-users/"),
            ("GET", "/api/feishu/users/"),
            ("GET", "/api/feishu/chats/"),
            ("GET", "/api/auth/feishu/avatar/"),
            ("POST", "/api/feishu/test-connection/"),
            ("POST", "/api/feishu/send-test-card/"),
            ("POST", "/api/feishu/approvals/instances/"),
        ] {
            let body = if method == "POST" {
                Body::from("{}")
            } else {
                Body::empty()
            };
            let response = service
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(uri)
                        .header("content-type", "application/json")
                        .body(body)
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                response.status(),
                StatusCode::UNAUTHORIZED,
                "route {method} {uri} must reject anonymous caller"
            );
        }

        let reporter_test_conn = service
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/feishu/test-connection/")
                    .header("content-type", "application/json")
                    .header("x-tasknexus-user-id", "7")
                    .header("x-tasknexus-role", "REPORTER")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(reporter_test_conn.status(), StatusCode::FORBIDDEN);

        let reporter_send_test = service
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/feishu/send-test-card/")
                    .header("content-type", "application/json")
                    .header("x-tasknexus-user-id", "7")
                    .header("x-tasknexus-role", "DEVELOPER")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(reporter_send_test.status(), StatusCode::FORBIDDEN);

        let huge_base64 = BASE64_STANDARD.encode(vec![b'a'; MAX_FILE_UPLOAD_BYTES + 1]);
        let oversized_res = service
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/_internal/mcp/feishu_send_file/call")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "arguments": {
                                "receive_id_type": "chat_id",
                                "receive_id": "oc_1",
                                "filename": "huge.bin",
                                "content_base64": huge_base64
                            }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(oversized_res.status(), StatusCode::BAD_REQUEST);
        assert!(
            read_json_body(oversized_res).await["detail"]
                .as_str()
                .unwrap()
                .contains("30 MB")
        );
    }

    #[tokio::test]
    async fn routes_feishu_docs_messaging_oauth_approval_and_hooks_end_to_end() {
        let urgent_hits = Arc::new(AtomicUsize::new(0));
        let image_hits = Arc::new(AtomicUsize::new(0));
        let reply_hits = Arc::new(AtomicUsize::new(0));
        let file_upload_hits = Arc::new(AtomicUsize::new(0));
        let urgent_clone = urgent_hits.clone();
        let image_clone = image_hits.clone();
        let reply_clone = reply_hits.clone();
        let file_clone = file_upload_hits.clone();

        let mock_feishu = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async {
                    Json(json!({
                        "code": 0,
                        "tenant_access_token": "t-mock-token",
                        "expire": 7200
                    }))
                }),
            )
            .route(
                "/open-apis/authen/v2/oauth/token",
                post(|| async {
                    Json(json!({
                        "code": 0,
                        "access_token": "u-refreshed-token",
                        "refresh_token": "ur-refreshed-2",
                        "expires_in": 7200,
                        "token_type": "Bearer",
                        "scope": "contact:user.base:readonly offline_access"
                    }))
                }),
            )
            .route(
                "/open-apis/im/v1/images",
                post(move || {
                    let counter = image_clone.clone();
                    async move {
                        let count = counter.fetch_add(1, Ordering::SeqCst) + 1;
                        Json(json!({ "code": 0, "data": { "image_key": format!("img_qr_{count}") } }))
                    }
                }),
            )
            .route(
                "/open-apis/im/v1/files",
                post(move || {
                    let counter = file_clone.clone();
                    async move {
                        counter.fetch_add(1, Ordering::SeqCst);
                        Json(json!({ "code": 0, "data": { "file_key": "file_key_123" } }))
                    }
                }),
            )
            .route(
                "/open-apis/im/v1/messages",
                post(|| async {
                    Json(json!({ "code": 0, "data": { "message_id": "om_sent_1" } }))
                }),
            )
            .route(
                "/open-apis/im/v1/messages/{message_id}/reply",
                post(move || {
                    let counter = reply_clone.clone();
                    async move {
                        counter.fetch_add(1, Ordering::SeqCst);
                        Json(json!({ "code": 0, "data": { "message_id": "om_reply_2" } }))
                    }
                }),
            )
            .route(
                "/open-apis/im/v1/messages/{message_id}/urgent_app",
                patch(move || {
                    let counter = urgent_clone.clone();
                    async move {
                        counter.fetch_add(1, Ordering::SeqCst);
                        Json(json!({ "code": 0, "data": { "invalid_user_id_list": [] } }))
                    }
                }),
            )
            .route(
                "/open-apis/approval/v4/approvals/{code}",
                get(|Path(code): Path<String>| async move {
                    Json(json!({
                        "code": 0,
                        "data": {
                            "approval_name": format!("审批_{code}"),
                            "status": "ACTIVE",
                            "form": "[{\"id\":\"w1\",\"type\":\"input\",\"name\":\"说明\"}]",
                            "node_list": []
                        }
                    }))
                }),
            )
            .route(
                "/open-apis/approval/v4/approvals/{code}/subscribe",
                post(|| async { Json(json!({ "code": 0 })) }),
            )
            .route(
                "/open-apis/approval/v4/instances",
                post(|| async {
                    Json(json!({ "code": 0, "data": { "instance_code": "INST_REAL_V4" } }))
                }),
            )
            .route(
                "/open-apis/approval/v4/instances/{instance_code}",
                get(|Path(code): Path<String>| async move {
                    Json(json!({
                        "code": 0,
                        "data": {
                            "approval_code": "AP_01",
                            "approval_name": "发布审批",
                            "status": "PENDING",
                            "open_id": "ou_applicant",
                            "timeline": [],
                            "task_list": []
                        },
                        "queried": code
                    }))
                }),
            )
            .route(
                "/open-apis/wiki/v2/spaces",
                get(|| async {
                    Json(json!({
                        "code": 0,
                        "data": {
                            "items": [{ "space_id": "sp_1", "name": "研发知识库" }],
                            "has_more": false
                        }
                    }))
                }),
            )
            .route(
                "/open-apis/wiki/v2/spaces/get_node",
                get(|| async {
                    Json(json!({
                        "code": 0,
                        "data": {
                            "node": {
                                "obj_type": "docx",
                                "obj_token": "doxcn_resolved",
                                "title": "发布手册"
                            }
                        }
                    }))
                }),
            )
            .route(
                "/open-apis/wiki/v2/spaces/{space_id}/nodes",
                get(|| async {
                    Json(json!({
                        "code": 0,
                        "data": {
                            "items": [{
                                "node_token": "wik_child_1",
                                "obj_token": "dox_child_1",
                                "obj_type": "docx",
                                "title": "子文档",
                                "has_child": false
                            }]
                        }
                    }))
                }),
            )
            .route(
                "/open-apis/docx/v1/documents/{doc_id}/raw_content",
                get(|| async {
                    Json(json!({ "code": 0, "data": { "content": "飞书云文档正文内容" } }))
                }),
            )
            .route(
                "/open-apis/docx/v1/documents/{doc_id}/blocks",
                get(|| async {
                    Json(json!({
                        "code": 0,
                        "data": {
                            "items": [{ "block_id": "blk_1", "block_type": 2 }],
                            "has_more": false
                        }
                    }))
                }),
            )
            .route(
                "/open-apis/contact/v3/users/find_by_department",
                get(|| async {
                    Json(json!({
                        "code": 0,
                        "data": {
                            "items": [
                                { "open_id": "ou_dir_1", "name": "王五" },
                                { "open_id": "ou_bound_1", "name": "张三目录名" }
                            ],
                            "has_more": false
                        }
                    }))
                }),
            );
        let feishu_base = spawn_mock_server(mock_feishu).await;

        let mock_host = Router::new()
            .route(
                "/_internal/host/plugins/feishu/config",
                get(|| async {
                    Json(json!({
                        "config": {
                            "domain": "feishu",
                            "app_id": "cli_e2e",
                            "redirect_uri": "https://wf.example.com/feishu-callback",
                            "site_url": "https://wf.example.com",
                            "callback_mode": "long_connection"
                        },
                        "secrets": {
                            "app_secret": "sec_e2e"
                        }
                    }))
                }),
            )
            .route(
                "/_internal/host/crypto/encrypt",
                post(|Json(body): Json<Value>| async move {
                    Json(json!({ "ciphertext": format!("enc:{}", body["plaintext"].as_str().unwrap()) }))
                }),
            )
            .route(
                "/_internal/host/crypto/decrypt",
                post(|Json(body): Json<Value>| async move {
                    let text = body["ciphertext"].as_str().unwrap();
                    Json(json!({ "plaintext": text.strip_prefix("enc:").unwrap_or(text) }))
                }),
            );
        let host_url = spawn_mock_server(mock_host).await;

        let mut plugin_state = LarkPluginState::with_pg(
            None,
            host_url,
            "jwt-secret".to_string(),
            None,
            "gw-tok".to_string(),
        );
        plugin_state.open_api_base_override = Some(feishu_base);
        plugin_state.bindings.insert(
            "42".to_string(),
            json!({
                "user_id": 42,
                "open_id": "ou_bound_1",
                "union_id": "on_union_42",
                "feishu_name": "张三",
                "username": "zhangsan",
                "extra": {
                    "access_token_encrypted": "enc:u-expired",
                    "refresh_token_encrypted": "enc:ur-old",
                    "expires_at": (Utc::now() - Duration::minutes(10)).to_rfc3339(),
                    "domain": "feishu",
                    "token_type": "Bearer",
                    "scope": "contact:user.base:readonly offline_access"
                }
            }),
        );
        let state = Arc::new(plugin_state);
        let service = build_service(state);

        let spaces_res = service
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/_internal/services/feishu.docs/call")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({ "method": "list_wiki_spaces", "payload": {} }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(spaces_res.status(), StatusCode::OK);
        assert_eq!(
            read_json_body(spaces_res).await["spaces"][0]["space_id"],
            json!("sp_1")
        );

        let doc_res = service
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/_internal/services/feishu.docs/call")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "method": "fetch_document_content",
                            "payload": { "document_url_or_token": "https://example.feishu.cn/wiki/wik_node_1" }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(doc_res.status(), StatusCode::OK);
        let doc_json = read_json_body(doc_res).await;
        assert_eq!(doc_json["token"], json!("doxcn_resolved"));
        assert_eq!(doc_json["title"], json!("发布手册"));
        assert_eq!(doc_json["content"], json!("飞书云文档正文内容"));

        let children_res = service
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/_internal/services/feishu.docs/call")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "method": "list_wiki_children",
                            "payload": { "space_id": "sp_1" }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(children_res.status(), StatusCode::OK);
        assert_eq!(
            read_json_body(children_res).await[0]["node_token"],
            json!("wik_child_1")
        );

        let blocks_res = service
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/_internal/services/feishu.docs/call")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "method": "get_document_blocks",
                            "payload": { "document_id": "doxcn_resolved" }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(blocks_res.status(), StatusCode::OK);
        assert_eq!(
            read_json_body(blocks_res).await["blocks"][0]["block_id"],
            json!("blk_1")
        );

        let env_res = service
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/_internal/third_party_accounts/resolve_env")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({ "provider": "feishu", "user_id": 42 }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(env_res.status(), StatusCode::OK);
        let env_json = read_json_body(env_res).await;
        assert_eq!(env_json["env"]["AUTH_FEISHU_OPEN_ID"], json!("ou_bound_1"));
        assert_eq!(
            env_json["env"]["AUTH_FEISHU_ACCESS_TOKEN"],
            json!("u-refreshed-token")
        );

        let appr_create = service
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/_internal/services/feishu.approval/call")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "method": "create_instance",
                            "payload": {
                                "approval_code": "AP_01",
                                "open_id": "ou_applicant",
                                "form": []
                            }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(appr_create.status(), StatusCode::OK);
        assert_eq!(
            read_json_body(appr_create).await["instance_code"],
            json!("INST_REAL_V4")
        );

        let appr_def = service
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/_internal/services/feishu.approval/call")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "method": "get_definition",
                            "payload": { "approval_code": "AP_01" }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(appr_def.status(), StatusCode::OK);
        assert_eq!(
            read_json_body(appr_def).await["approval_name"],
            json!("审批_AP_01")
        );

        let send_file_res = service
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/_internal/components/feishu_send_file/execute")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "inputs": {
                                "receive_id_type": "chat_id",
                                "receive_id": "oc_release",
                                "filename": "report.pdf",
                                "content_text": "build report"
                            }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(send_file_res.status(), StatusCode::OK);
        let send_file_json = read_json_body(send_file_res).await;
        assert_eq!(send_file_json["outputs"]["file_key"], json!("file_key_123"));
        assert_eq!(send_file_json["outputs"]["message_id"], json!("om_sent_1"));
        assert_eq!(file_upload_hits.load(Ordering::SeqCst), 1);

        let mcp_users = service
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/_internal/mcp/feishu_list_users/call")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({ "arguments": { "keyword": "zhangsan" } }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(mcp_users.status(), StatusCode::OK);
        let mcp_users_json = read_json_body(mcp_users).await;
        assert_eq!(mcp_users_json["users"].as_array().unwrap().len(), 1);
        assert_eq!(mcp_users_json["users"][0]["source"], json!("bound"));

        let hook_payload = json!({
            "task_id": 9001,
            "status": "FAILED",
            "task_name": "发版任务",
            "workflow_name": "生产发布",
            "notify_enabled": true,
            "notify_user_ids": [42],
            "notify_channels": {
                "feishu": {
                    "enabled": true,
                    "targets": ["ou_extra", "oc_chat_1"],
                    "urgent_mode": "app"
                }
            },
            "links": [
                {
                    "label": "下载安装包",
                    "url": "https://cdn.example.com/pkg.apk",
                    "show_qrcode": true
                }
            ]
        });
        let first_hook = service
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/_internal/hooks/task_terminal")
                    .header("content-type", "application/json")
                    .body(Body::from(hook_payload.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(first_hook.status(), StatusCode::OK);
        let first_hook_json = read_json_body(first_hook).await;
        assert_eq!(first_hook_json["delivered"], json!(3));
        assert_eq!(image_hits.load(Ordering::SeqCst), 1);
        assert_eq!(urgent_hits.load(Ordering::SeqCst), 3);

        let second_hook = service
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/_internal/hooks/task_waiting_approval")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "task_id": 9001,
                            "backend_node_id": "node_gate",
                            "title": "发布确认",
                            "instructions": "核对镜像版本",
                            "notify_enabled": true,
                            "notify_user_ids": [42],
                            "notify_channels": {
                                "feishu": {
                                    "enabled": true,
                                    "targets": ["ou_extra", "oc_chat_1"],
                                    "urgent_mode": "app"
                                }
                            }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(second_hook.status(), StatusCode::OK);
        assert_eq!(reply_hits.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn builds_notification_cards_with_interactive_and_webhook_variants() {
        let intervention_card = notifications::build_manual_intervention_card(
            &notifications::ManualInterventionCardInput {
                task_id: 12,
                project_id: Some(3),
                backend_node_id: "node_err",
                title: "❌ 节点失败",
                message: "构建失败",
                card_color: "red",
                can_retry: true,
                can_skip: true,
                can_revoke: true,
                error_summary: "Exit code 1",
                detail_url: "https://wf.example.com/tasks/12",
                include_interactive_actions: true,
            },
        );
        let elements = intervention_card["body"]["elements"].as_array().unwrap();
        assert!(elements.iter().any(|el| el["tag"] == json!("collapsible_panel")));
        assert!(elements.iter().any(|el| {
            el["tag"] == json!("button")
                && el["behaviors"][0]["value"]["action_type"] == json!("feishu_task_intervention")
        }));

        let approval_card = notifications::build_waiting_approval_card(
            &notifications::WaitingApprovalCardInput {
                task_id: 12,
                project_id: Some(3),
                backend_node_id: "node_gate",
                task_name: "发版",
                workflow_name: "发布流",
                approval_title: "正式上线",
                instructions: "确认回滚预案",
                detail_url: "https://wf.example.com/tasks/12",
                include_interactive_actions: true,
            },
        );
        let approval_elements = approval_card["body"]["elements"].as_array().unwrap();
        assert!(approval_elements.iter().any(|el| el["tag"] == json!("form")));

        let interaction_card = notifications::build_waiting_interaction_card(
            12,
            "发版",
            "发布流",
            "AI 决策",
            "确认是否继续",
            "https://wf.example.com/tasks/12/chat",
            "https://wf.example.com/tasks/12",
        );
        let interaction_elements = interaction_card["body"]["elements"].as_array().unwrap();
        assert!(interaction_elements.iter().any(|element| {
            element["tag"] == json!("button")
                && element["behaviors"][0]["default_url"]
                    == json!("https://wf.example.com/tasks/12/chat")
        }));
    }

    #[tokio::test]
    async fn dispatches_intervention_and_approval_callbacks_via_host_api_and_syncs_avatar() {
        let retry_hits = Arc::new(AtomicUsize::new(0));
        let approval_hits = Arc::new(AtomicUsize::new(0));
        let card_update_hits = Arc::new(AtomicUsize::new(0));
        let avatar_sync_hits = Arc::new(AtomicUsize::new(0));
        let retry_clone = retry_hits.clone();
        let approval_clone = approval_hits.clone();
        let card_update_clone = card_update_hits.clone();
        let avatar_sync_clone = avatar_sync_hits.clone();

        let mock_feishu = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async {
                    Json(json!({
                        "code": 0,
                        "tenant_access_token": "t-cb-tok",
                        "expire": 7200
                    }))
                }),
            )
            .route(
                "/open-apis/im/v1/messages/{message_id}",
                patch(move || {
                    let counter = card_update_clone.clone();
                    async move {
                        counter.fetch_add(1, Ordering::SeqCst);
                        Json(json!({ "code": 0 }))
                    }
                }),
            )
            .route(
                "/open-apis/im/v1/messages",
                post(|Json(body): Json<Value>| async move {
                    let content = body["content"].as_str().unwrap_or("");
                    assert!(content.contains("张三"));
                    Json(json!({ "code": 0, "data": { "message_id": "om_utf8_1" } }))
                }),
            )
            .route(
                "/open-apis/approval/v4/tasks/approve",
                post(|| async { Json(json!({ "code": 0 })) }),
            )
            .route(
                "/open-apis/approval/v4/tasks/reject",
                post(|| async { Json(json!({ "code": 0 })) }),
            )
            .route(
                "/open-apis/approval/v4/instances/cancel",
                post(|| async { Json(json!({ "code": 0 })) }),
            );
        let feishu_base = spawn_mock_server(mock_feishu).await;

        let mock_host = Router::new()
            .route(
                "/_internal/host/plugins/feishu/config",
                get(|| async {
                    Json(json!({
                        "config": {
                            "domain": "feishu",
                            "app_id": "cli_cb_test",
                            "redirect_uri": "https://wf.example.com/feishu-callback",
                            "callback_mode": "long_connection"
                        },
                        "secrets": { "app_secret": "sec_cb_test" }
                    }))
                }),
            )
            .route(
                "/api/tasks/{task_id}/node_retry",
                post(move |headers: HeaderMap, Json(body): Json<Value>| {
                    let counter = retry_clone.clone();
                    async move {
                        assert!(headers.get("authorization").is_some());
                        assert_eq!(body["node_id"], json!("node_fail_1"));
                        counter.fetch_add(1, Ordering::SeqCst);
                        Json(json!({ "ok": true }))
                    }
                }),
            )
            .route(
                "/api/tasks/{task_id}/node_approval",
                post(move |headers: HeaderMap, Json(body): Json<Value>| {
                    let counter = approval_clone.clone();
                    async move {
                        assert!(headers.get("authorization").is_some());
                        assert_eq!(body["action"], json!("approve"));
                        assert_eq!(body["comment"], json!("确认上线"));
                        counter.fetch_add(1, Ordering::SeqCst);
                        Json(json!({ "ok": true }))
                    }
                }),
            )
            .route(
                "/_internal/host/users/{user_id}/avatar-sync-if-empty",
                post(move |Json(body): Json<Value>| {
                    let counter = avatar_sync_clone.clone();
                    async move {
                        assert_eq!(body["source"], json!("feishu"));
                        counter.fetch_add(1, Ordering::SeqCst);
                        Json(json!({ "synced": true }))
                    }
                }),
            );
        let host_url = spawn_mock_server(mock_host).await;

        let mut plugin_state = LarkPluginState::with_pg(
            None,
            host_url,
            "test-jwt-secret".to_string(),
            None,
            "gw-tok-cb".to_string(),
        );
        plugin_state.open_api_base_override = Some(feishu_base);
        let state = Arc::new(plugin_state);
        let service = build_service(state);

        let bind_response = service
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/auth/feishu/bind/")
                    .header("content-type", "application/json")
                    .header("x-tasknexus-user-id", "7")
                    .header("x-tasknexus-username", "%E5%BC%A0%E4%B8%89")
                    .body(Body::from(
                        json!({
                            "open_id": "ou_zhangsan",
                            "feishu_name": "张三",
                            "avatar_url": "https://cdn.example.com/avatar.png"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bind_response.status(), StatusCode::OK);
        assert_eq!(avatar_sync_hits.load(Ordering::SeqCst), 1);

        let test_card_response = service
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/feishu/send-test-card/")
                    .header("content-type", "application/json")
                    .header("x-tasknexus-user-id", "7")
                    .header("x-tasknexus-username", "%E5%BC%A0%E4%B8%89")
                    .header("x-tasknexus-role", "OWNER")
                    .body(Body::from(
                        json!({ "target_type": "open_id", "target_id": "ou_zhangsan" }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(test_card_response.status(), StatusCode::OK);

        let unbound_callback = service
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/feishu/internal/ws-event/")
                    .header("content-type", "application/json")
                    .header("authorization", "Bearer gw-tok-cb")
                    .body(Body::from(
                        json!({
                            "event_type": "card.action.trigger",
                            "app_id": "cli_cb_test",
                            "payload": {
                                "event": {
                                    "action": {
                                        "value": {
                                            "action_type": "feishu_task_intervention",
                                            "task_id": 55,
                                            "backend_node_id": "node_fail_1",
                                            "intervention_action": "retry"
                                        }
                                    },
                                    "operator": { "open_id": "ou_stranger" },
                                    "context": { "open_message_id": "om_1" }
                                }
                            }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unbound_callback.status(), StatusCode::OK);
        assert_eq!(read_json_body(unbound_callback).await["toast"]["type"], json!("error"));

        let retry_callback = service
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/feishu/internal/ws-event/")
                    .header("content-type", "application/json")
                    .header("authorization", "Bearer gw-tok-cb")
                    .body(Body::from(
                        json!({
                            "event_type": "card.action.trigger",
                            "app_id": "cli_cb_test",
                            "payload": {
                                "event": {
                                    "action": {
                                        "value": {
                                            "action_type": "feishu_task_intervention",
                                            "task_id": 55,
                                            "backend_node_id": "node_fail_1",
                                            "intervention_action": "retry"
                                        }
                                    },
                                    "operator": { "open_id": "ou_zhangsan" },
                                    "context": { "open_message_id": "om_1" }
                                }
                            }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(retry_callback.status(), StatusCode::OK);
        assert_eq!(read_json_body(retry_callback).await["toast"]["type"], json!("success"));
        assert_eq!(retry_hits.load(Ordering::SeqCst), 1);

        let approval_callback = service
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/feishu/internal/ws-event/")
                    .header("content-type", "application/json")
                    .header("authorization", "Bearer gw-tok-cb")
                    .body(Body::from(
                        json!({
                            "event_type": "card.action.trigger",
                            "app_id": "cli_cb_test",
                            "payload": {
                                "event": {
                                    "action": {
                                        "value": {
                                            "action_type": "feishu_manual_approval_gate",
                                            "task_id": 55,
                                            "backend_node_id": "node_gate_1",
                                            "gate_action": "approve"
                                        },
                                        "form_value": { "comment": "确认上线" }
                                    },
                                    "operator": { "open_id": "ou_zhangsan" },
                                    "context": { "open_message_id": "om_2" }
                                }
                            }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(approval_callback.status(), StatusCode::OK);
        assert_eq!(read_json_body(approval_callback).await["toast"]["type"], json!("success"));
        assert_eq!(approval_hits.load(Ordering::SeqCst), 1);
        assert_eq!(card_update_hits.load(Ordering::SeqCst), 2);

        let approve_task_res = service
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/_internal/services/feishu.approval/call")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "method": "approve_task",
                            "payload": {
                                "approval_code": "AP_01",
                                "instance_code": "INST_1",
                                "open_id": "ou_zhangsan",
                                "task_id": "task_1",
                                "comment": "同意"
                            }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(approve_task_res.status(), StatusCode::OK);

        let cancel_res = service
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/_internal/services/feishu.approval/call")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "method": "cancel_instance",
                            "payload": {
                                "approval_code": "AP_01",
                                "instance_code": "INST_1",
                                "open_id": "ou_zhangsan"
                            }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(cancel_res.status(), StatusCode::OK);
    }

    #[test]
    fn validates_plugin_manifest_completeness_and_gateway_container_image() {
        let raw = include_str!("../plugin.json");
        let manifest: Value = serde_json::from_str(raw).unwrap();
        assert_eq!(manifest["id"], json!("feishu"));
        assert_eq!(manifest["version"], json!(env!("CARGO_PKG_VERSION")));
        assert_eq!(
            manifest["managed_services"][0]["container"]["image"],
            json!("registry.cn-hangzhou.aliyuncs.com/tasknexus/feishu-gateway:2.0.0")
        );
        assert!(manifest["permissions"].as_object().unwrap().len() >= 6);
        assert!(!manifest["permission_groups"].as_array().unwrap().is_empty());
        assert_eq!(
            manifest["services"],
            json!(["feishu.messaging", "feishu.oauth", "feishu.approval", "feishu.docs"])
        );
        assert!(!manifest["third_party_account_providers"].as_array().unwrap().is_empty());
        assert!(!manifest["anonymous_routes"].as_array().unwrap().is_empty());
        for component in manifest["components"].as_array().unwrap() {
            assert!(component["inputs_schema"]["properties"].is_object());
            assert!(component["outputs_schema"]["properties"].is_object());
        }
        for tool in manifest["mcp_tools"].as_array().unwrap() {
            assert!(tool["input_schema"]["properties"].is_object());
        }
    }
}
