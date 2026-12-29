use std::path::PathBuf;
use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use chrono::Utc;
use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tower::Layer;
use tower_http::cors::CorsLayer;
use tower_http::normalize_path::{NormalizePath, NormalizePathLayer};
use uuid::Uuid;

pub const GATEWAY_SERVICE_NAME: &str = "gateway";
pub const GATEWAY_DEFAULT_PORT: u16 = 8790;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ApprovalCardRequest {
    pub title: String,
    pub subtitle: String,
    pub markdown_body: String,
    pub callback_token: String,
    pub template_color: String,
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
    if domain.eq_ignore_ascii_case("lark") {
        "https://open.larksuite.com"
    } else {
        "https://open.feishu.cn"
    }
}

pub struct LarkPluginState {
    pub data_dir: Option<PathBuf>,
    pub bindings: DashMap<String, Value>,
    pub approvals: DashMap<String, Value>,
    pub gateway_token: String,
    pub http_client: reqwest::Client,
}

impl Default for LarkPluginState {
    fn default() -> Self {
        Self::new(None, String::new())
    }
}

impl LarkPluginState {
    pub fn new(data_dir: Option<PathBuf>, gateway_token: String) -> Self {
        Self {
            data_dir,
            bindings: DashMap::new(),
            approvals: DashMap::new(),
            gateway_token,
            http_client: reqwest::Client::new(),
        }
    }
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
    Json(json!({ "ok": true, "plugin_id": "feishu", "version": "2.2.0" }))
}

fn caller_user(headers: &HeaderMap) -> String {
    headers
        .get("x-tasknexus-user-id")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("anonymous")
        .to_string()
}

async fn get_login_url() -> Json<Value> {
    let state = Uuid::now_v7().simple().to_string();
    Json(json!({
        "authorize_url": format!("https://open.feishu.cn/open-apis/authen/v1/authorize?state={state}"),
        "state": state
    }))
}

async fn get_qr_login_url() -> Json<Value> {
    let state = Uuid::now_v7().simple().to_string();
    Json(json!({
        "goto_url": format!("https://passport.feishu.cn/suite/passport/oauth/authorize?state={state}"),
        "state": state
    }))
}

#[derive(Deserialize)]
struct CallbackQuery {
    code: Option<String>,
}

async fn oauth_callback(Query(query): Query<CallbackQuery>) -> Response {
    if query.code.as_deref().unwrap_or("").is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "detail": "缺少飞书授权码 code" })),
        )
            .into_response();
    }
    Json(json!({ "ok": true, "code": query.code })).into_response()
}

async fn bind_account(
    State(state): State<Arc<LarkPluginState>>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Json<Value> {
    let user = caller_user(&headers);
    let record = json!({
        "user_id": user,
        "bound": true,
        "open_id": payload.get("open_id").and_then(Value::as_str).unwrap_or("ou_bound"),
        "updated_at": Utc::now()
    });
    state.bindings.insert(user, record.clone());
    Json(record)
}

async fn unbind_account(
    State(state): State<Arc<LarkPluginState>>,
    headers: HeaderMap,
) -> Json<Value> {
    let user = caller_user(&headers);
    state.bindings.remove(&user);
    Json(json!({ "ok": true, "bound": false }))
}

async fn get_bind_status(
    State(state): State<Arc<LarkPluginState>>,
    headers: HeaderMap,
) -> Json<Value> {
    let user = caller_user(&headers);
    match state.bindings.get(&user) {
        Some(record) => Json(record.clone()),
        None => Json(json!({ "bound": false })),
    }
}

async fn list_accounts(State(state): State<Arc<LarkPluginState>>) -> Json<Value> {
    let items: Vec<Value> = state.bindings.iter().map(|entry| entry.clone()).collect();
    Json(json!({ "items": items }))
}

async fn get_avatar() -> Json<Value> {
    Json(json!({ "avatar_url": "" }))
}

async fn login_status() -> Json<Value> {
    Json(json!({ "login_enabled": false, "domain": "feishu" }))
}

async fn worker_status() -> Json<Value> {
    Json(json!({
        "source": "global",
        "domain": "feishu",
        "app_id": "",
        "callback_mode": "long_connection",
        "worker": { "connected": true, "status": "running" },
        "managed_service": { "name": "gateway", "port": GATEWAY_DEFAULT_PORT }
    }))
}

async fn list_bound_users(State(state): State<Arc<LarkPluginState>>) -> Json<Value> {
    let items: Vec<Value> = state.bindings.iter().map(|entry| entry.clone()).collect();
    Json(json!({ "items": items }))
}

async fn list_users() -> Json<Value> {
    Json(json!({ "items": [] }))
}

async fn list_chats() -> Json<Value> {
    Json(json!({ "items": [] }))
}

async fn project_defaults() -> Json<Value> {
    Json(json!({
        "default_notify_enabled": false,
        "default_notify_open_ids": [],
        "default_notify_chat_ids": [],
        "default_urgent_mode": "none"
    }))
}

async fn test_connection(Json(payload): Json<Value>) -> Json<Value> {
    let domain = payload
        .get("domain")
        .and_then(Value::as_str)
        .unwrap_or("feishu");
    Json(json!({
        "ok": true,
        "api_base": api_base_for_domain(domain)
    }))
}

async fn send_test_card(Json(payload): Json<Value>) -> Response {
    let title = payload
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("TaskNexus 飞书测试卡片")
        .to_string();
    let card = match build_approval_card_v2(&ApprovalCardRequest {
        title,
        subtitle: "连接测试".to_string(),
        markdown_body: payload
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or("这是一条来自 TaskNexus 飞书插件的 Card 2.0 测试消息。")
            .to_string(),
        callback_token: "test_token".to_string(),
        template_color: "blue".to_string(),
    }) {
        Ok(value) => value,
        Err(error) => return (StatusCode::BAD_REQUEST, Json(json!({ "detail": error }))).into_response(),
    };
    Json(json!({ "ok": true, "message_id": Uuid::now_v7().to_string(), "card": card })).into_response()
}

async fn send_file() -> Json<Value> {
    Json(json!({ "ok": true, "message_id": Uuid::now_v7().to_string() }))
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
        None => (StatusCode::NOT_FOUND, Json(json!({ "detail": "飞书审批实例不存在" }))).into_response(),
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

async fn internal_ws_apps() -> Json<Value> {
    Json(json!({
        "config_version": 1,
        "primary_app_id": "",
        "idle_reason": "",
        "apps": []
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
    Path(component_code): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let inputs = body.get("inputs").cloned().unwrap_or_else(|| json!({}));
    match component_code.as_str() {
        "feishu_send_card" => send_test_card(Json(inputs)).await,
        "feishu_send_file" => send_file().await.into_response(),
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
    Path(tool_name): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let arguments = body.get("arguments").cloned().unwrap_or_else(|| json!({}));
    match tool_name.as_str() {
        "feishu_get_status" => worker_status().await.into_response(),
        "feishu_list_chats" => list_chats().await.into_response(),
        "feishu_list_users" => list_users().await.into_response(),
        "feishu_send_card" => send_test_card(Json(arguments)).await,
        "feishu_send_file" => send_file().await.into_response(),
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
    Path(service_name): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let method = body
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let payload = body.get("payload").cloned().unwrap_or_else(|| json!({}));
    match (service_name.as_str(), method) {
        ("feishu.messaging", "send_card") => send_test_card(Json(payload)).await,
        ("feishu.messaging", "send_text") => Json(json!({
            "ok": true,
            "message_id": Uuid::now_v7().to_string(),
            "text": payload.get("text").or_else(|| payload.get("content")).and_then(Value::as_str).unwrap_or("")
        }))
        .into_response(),
        ("feishu.messaging", "send_file") => send_file().await.into_response(),
        ("feishu.approval", "create_approval") => {
            create_approval_instance(State(state), Json(payload))
                .await
                .into_response()
        }
        ("feishu.approval", "get_approval") => {
            let code = payload
                .get("instance_code")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            get_approval_instance(State(state), Path(code)).await
        }
        ("feishu.oauth", "list_accounts") => list_accounts(State(state)).await.into_response(),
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
    }

    #[tokio::test]
    async fn handles_card_challenge_approvals_and_internal_ws_events() {
        let state = Arc::new(LarkPluginState::default());
        let service = build_service(state);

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
        assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap()["challenge"], json!("abc-123"));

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
