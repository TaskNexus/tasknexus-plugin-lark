use std::collections::BTreeSet;

use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::LarkPluginState;
use crate::config::{FeishuCredentials, resolve_effective_credentials};
use crate::feishu_api::get_tenant_access_token;

const UNSUPPORTED_FORM_WIDGET_TYPES: &[&str] = &[
    "text",
    "mutableGroup",
    "account",
    "serialNumber",
    "tripGroup",
    "apaascorehrOnboardingGroup",
    "apaascorehrRegularateGroup",
    "remedyGroupV2",
    "apaascorehrJobAdjustGroup",
    "apaascorehrOffboardingGroup",
];

pub async fn get_approval_definition(
    state: &LarkPluginState,
    approval_code: &str,
    project_id: Option<i64>,
    credentials_override: Option<&FeishuCredentials>,
) -> Result<Value, String> {
    let normalized_code = approval_code.trim();
    if normalized_code.is_empty() {
        return Err("审批定义 approval_code 不能为空。".to_string());
    }
    let resolved = match credentials_override {
        Some(credentials) => credentials.clone(),
        None => resolve_effective_credentials(state, project_id).await,
    };
    let token = get_tenant_access_token(state, &resolved, false).await?;
    let response = state
        .http_client
        .get(format!(
            "{}/approval/v4/approvals/{normalized_code}",
            resolved.endpoints.open_base_url
        ))
        .query(&[("locale", "zh-CN"), ("with_admin_id", "false")])
        .header("Authorization", format!("Bearer {token}"))
        .send()
        .await
        .map_err(|error| format!("获取飞书审批定义失败：{error}"))?;
    let status = response.status();
    let data: Value = response.json().await.unwrap_or_else(|_| json!({}));
    if status != StatusCode::OK || data.get("code").and_then(Value::as_i64) != Some(0) {
        let message = data.get("msg").and_then(Value::as_str).unwrap_or("未知错误");
        return Err(format!(
            "获取飞书审批定义失败（需开通 approval:approval:readonly 权限）：{message}"
        ));
    }
    let detail = data.get("data").cloned().unwrap_or_else(|| json!({}));
    let parsed_form: Vec<Value> = match detail.get("form") {
        Some(Value::String(raw_text)) if !raw_text.trim().is_empty() => {
            serde_json::from_str::<Vec<Value>>(raw_text).unwrap_or_default()
        }
        Some(Value::Array(items)) => items.clone(),
        _ => Vec::new(),
    };
    let unsupported_types: Vec<String> = parsed_form
        .iter()
        .filter_map(|widget| widget.get("type").and_then(Value::as_str))
        .filter(|widget_type| UNSUPPORTED_FORM_WIDGET_TYPES.contains(widget_type))
        .map(str::to_string)
        .collect::<BTreeSet<String>>()
        .into_iter()
        .collect();
    let node_list = detail
        .get("node_list")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Ok(json!({
        "approval_code": normalized_code,
        "approval_name": detail.get("approval_name").and_then(Value::as_str).unwrap_or("").trim(),
        "status": detail.get("status").and_then(Value::as_str).unwrap_or("").trim(),
        "form": parsed_form,
        "node_list": node_list,
        "unsupported_widget_types": unsupported_types
    }))
}

pub async fn subscribe_approval_definition(
    state: &LarkPluginState,
    approval_code: &str,
    credentials: &FeishuCredentials,
) -> bool {
    let normalized_code = approval_code.trim();
    if normalized_code.is_empty() {
        return false;
    }
    let Ok(token) = get_tenant_access_token(state, credentials, false).await else {
        return false;
    };
    let Ok(response) = state
        .http_client
        .post(format!(
            "{}/approval/v4/approvals/{normalized_code}/subscribe",
            credentials.endpoints.open_base_url
        ))
        .header("Authorization", format!("Bearer {token}"))
        .send()
        .await
    else {
        return false;
    };
    let status = response.status();
    let data: Value = response.json().await.unwrap_or_else(|_| json!({}));
    let code = data.get("code").and_then(Value::as_i64);
    status == StatusCode::OK && matches!(code, Some(0) | Some(1390007))
}

#[derive(Debug, Clone)]
pub struct CreateApprovalInstanceRequest {
    pub approval_code: String,
    pub open_id: String,
    pub form: Value,
    pub node_approver_open_id_list: Option<Value>,
    pub uuid_key: String,
    pub auto_subscribe: bool,
}

pub async fn create_approval_instance(
    state: &LarkPluginState,
    request: &CreateApprovalInstanceRequest,
    project_id: Option<i64>,
    credentials_override: Option<&FeishuCredentials>,
) -> Result<Value, String> {
    let normalized_code = request.approval_code.trim();
    let normalized_open_id = request.open_id.trim();
    if normalized_code.is_empty() {
        return Err("审批定义 approval_code 不能为空。".to_string());
    }
    if normalized_open_id.is_empty() {
        return Err("审批发起人 open_id 不能为空。".to_string());
    }
    let resolved = match credentials_override {
        Some(credentials) => credentials.clone(),
        None => resolve_effective_credentials(state, project_id).await,
    };
    if request.auto_subscribe {
        let _ = subscribe_approval_definition(state, normalized_code, &resolved).await;
    }
    let token = get_tenant_access_token(state, &resolved, false).await?;
    let serialized_form = match &request.form {
        Value::Array(_) => serde_json::to_string(&request.form)
            .map_err(|error| format!("序列化审批表单失败：{error}"))?,
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                "[]".to_string()
            } else {
                trimmed.to_string()
            }
        }
        _ => "[]".to_string(),
    };

    let mut payload = json!({
        "approval_code": normalized_code,
        "open_id": normalized_open_id,
        "form": serialized_form
    });
    if let Some(approvers) = &request.node_approver_open_id_list {
        if approvers.as_array().is_some_and(|items| !items.is_empty()) {
            if let Some(object) = payload.as_object_mut() {
                object.insert("node_approver_open_id_list".to_string(), approvers.clone());
            }
        }
    }
    let clean_uuid = request.uuid_key.trim();
    if !clean_uuid.is_empty() {
        if let Some(object) = payload.as_object_mut() {
            object.insert("uuid".to_string(), json!(clean_uuid));
        }
    }

    let response = state
        .http_client
        .post(format!(
            "{}/approval/v4/instances",
            resolved.endpoints.open_base_url
        ))
        .header("Authorization", format!("Bearer {token}"))
        .json(&payload)
        .send()
        .await
        .map_err(|error| format!("创建飞书原生审批实例失败：{error}"))?;
    let status = response.status();
    let data: Value = response.json().await.unwrap_or_else(|_| json!({}));
    if status != StatusCode::OK || data.get("code").and_then(Value::as_i64) != Some(0) {
        let message = data.get("msg").and_then(Value::as_str).unwrap_or("未知错误");
        return Err(format!(
            "创建飞书原生审批实例失败（需开通 approval:approval 权限）：{message}"
        ));
    }
    let instance_code = data
        .pointer("/data/instance_code")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    Ok(json!({
        "approval_code": normalized_code,
        "instance_code": instance_code
    }))
}

pub async fn get_approval_instance(
    state: &LarkPluginState,
    instance_code: &str,
    project_id: Option<i64>,
    credentials_override: Option<&FeishuCredentials>,
) -> Result<Value, String> {
    let normalized_instance = instance_code.trim();
    if normalized_instance.is_empty() {
        return Err("审批实例 instance_code 不能为空。".to_string());
    }
    let resolved = match credentials_override {
        Some(credentials) => credentials.clone(),
        None => resolve_effective_credentials(state, project_id).await,
    };
    let token = get_tenant_access_token(state, &resolved, false).await?;
    let response = state
        .http_client
        .get(format!(
            "{}/approval/v4/instances/{normalized_instance}",
            resolved.endpoints.open_base_url
        ))
        .query(&[("locale", "zh-CN"), ("user_id_type", "open_id")])
        .header("Authorization", format!("Bearer {token}"))
        .send()
        .await
        .map_err(|error| format!("查询飞书审批实例失败：{error}"))?;
    let status = response.status();
    let data: Value = response.json().await.unwrap_or_else(|_| json!({}));
    if status != StatusCode::OK || data.get("code").and_then(Value::as_i64) != Some(0) {
        let message = data.get("msg").and_then(Value::as_str).unwrap_or("未知错误");
        return Err(format!("查询飞书审批实例失败：{message}"));
    }
    let detail = data.get("data").cloned().unwrap_or_else(|| json!({}));
    Ok(json!({
        "instance_code": normalized_instance,
        "approval_code": detail.get("approval_code").and_then(Value::as_str).unwrap_or("").trim(),
        "approval_name": detail.get("approval_name").and_then(Value::as_str).unwrap_or("").trim(),
        "status": detail.get("status").and_then(Value::as_str).unwrap_or("").trim(),
        "open_id": detail.get("open_id").and_then(Value::as_str).unwrap_or("").trim(),
        "start_time": detail.get("start_time").cloned().unwrap_or(Value::Null),
        "end_time": detail.get("end_time").cloned().unwrap_or(Value::Null),
        "timeline": detail.get("timeline").and_then(Value::as_array).cloned().unwrap_or_default(),
        "task_list": detail.get("task_list").and_then(Value::as_array).cloned().unwrap_or_default()
    }))
}

pub async fn cancel_approval_instance(
    state: &LarkPluginState,
    approval_code: &str,
    instance_code: &str,
    open_id: &str,
    project_id: Option<i64>,
    credentials_override: Option<&FeishuCredentials>,
) -> Result<bool, String> {
    let normalized_code = approval_code.trim();
    let normalized_instance = instance_code.trim();
    let normalized_open_id = open_id.trim();
    if normalized_code.is_empty() || normalized_instance.is_empty() || normalized_open_id.is_empty()
    {
        return Err("撤回飞书审批实例缺少 approval_code、instance_code 或 open_id。".to_string());
    }
    let resolved = match credentials_override {
        Some(credentials) => credentials.clone(),
        None => resolve_effective_credentials(state, project_id).await,
    };
    let token = get_tenant_access_token(state, &resolved, false).await?;
    let response = state
        .http_client
        .post(format!(
            "{}/approval/v4/instances/cancel",
            resolved.endpoints.open_base_url
        ))
        .query(&[("user_id_type", "open_id")])
        .header("Authorization", format!("Bearer {token}"))
        .json(&json!({
            "approval_code": normalized_code,
            "instance_code": normalized_instance,
            "user_id": normalized_open_id
        }))
        .send()
        .await
        .map_err(|error| format!("撤回飞书审批实例失败：{error}"))?;
    let status = response.status();
    let data: Value = response.json().await.unwrap_or_else(|_| json!({}));
    if status != StatusCode::OK || data.get("code").and_then(Value::as_i64) != Some(0) {
        let message = data.get("msg").and_then(Value::as_str).unwrap_or("未知错误");
        return Err(format!("撤回飞书审批实例失败：{message}"));
    }
    Ok(true)
}

pub async fn operate_approval_task(
    state: &LarkPluginState,
    action: &str,
    approval_code: &str,
    instance_code: &str,
    open_id: &str,
    task_id: &str,
    comment: &str,
    project_id: Option<i64>,
) -> Result<Value, String> {
    let endpoint_action = match action.trim().to_ascii_lowercase().as_str() {
        "approve" => "approve",
        "reject" => "reject",
        _ => return Err("审批任务动作仅支持 approve 或 reject。".to_string()),
    };
    let normalized_code = approval_code.trim();
    let normalized_instance = instance_code.trim();
    let normalized_open_id = open_id.trim();
    let normalized_task_id = task_id.trim();
    if normalized_code.is_empty()
        || normalized_instance.is_empty()
        || normalized_open_id.is_empty()
        || normalized_task_id.is_empty()
    {
        return Err(
            "处理飞书审批任务缺少 approval_code、instance_code、open_id 或 task_id。".to_string(),
        );
    }
    let resolved = resolve_effective_credentials(state, project_id).await;
    let token = get_tenant_access_token(state, &resolved, false).await?;
    let mut payload = json!({
        "approval_code": normalized_code,
        "instance_code": normalized_instance,
        "user_id": normalized_open_id,
        "task_id": normalized_task_id
    });
    if !comment.trim().is_empty() {
        if let Some(object) = payload.as_object_mut() {
            object.insert("comment".to_string(), json!(comment.trim()));
        }
    }
    let response = state
        .http_client
        .post(format!(
            "{}/approval/v4/tasks/{endpoint_action}",
            resolved.endpoints.open_base_url
        ))
        .query(&[("user_id_type", "open_id")])
        .header("Authorization", format!("Bearer {token}"))
        .json(&payload)
        .send()
        .await
        .map_err(|error| format!("处理飞书审批任务失败：{error}"))?;
    let status = response.status();
    let data: Value = response.json().await.unwrap_or_else(|_| json!({}));
    if status != StatusCode::OK || data.get("code").and_then(Value::as_i64) != Some(0) {
        let message = data.get("msg").and_then(Value::as_str).unwrap_or("未知错误");
        return Err(format!("处理飞书审批任务失败：{message}"));
    }
    Ok(json!({
        "ok": true,
        "action": endpoint_action,
        "approval_code": normalized_code,
        "instance_code": normalized_instance,
        "task_id": normalized_task_id
    }))
}

pub async fn handle_approval_status_event(state: &LarkPluginState, event_payload: &Value) -> Value {
    let instance_code = event_payload
        .get("instance_code")
        .or_else(|| event_payload.pointer("/object/instance_code"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if instance_code.is_empty() {
        return json!({});
    }
    let status_value = event_payload
        .get("status")
        .or_else(|| event_payload.pointer("/object/status"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_uppercase();
    let approval_code = event_payload
        .get("approval_code")
        .or_else(|| event_payload.pointer("/object/approval_code"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let operate_time = event_payload
        .get("operate_time")
        .or_else(|| event_payload.pointer("/object/operate_time"))
        .cloned()
        .unwrap_or_else(|| json!(""));
    let record = json!({
        "type": "approval_instance",
        "approval_code": approval_code,
        "instance_code": instance_code,
        "status": status_value,
        "operate_time": operate_time
    });
    state
        .approval_statuses
        .insert(instance_code.clone(), record.clone());
    if let Some(pool) = &state.pool {
        let _ = sqlx::query(
            "UPDATE public.tasks_taskinstance
             SET execution_data = jsonb_set(
                 COALESCE(execution_data, '{}'::jsonb),
                 '{feishu_approval_status}',
                 $2::jsonb,
                 true
             )
             WHERE execution_data->>'feishu_approval_instance_code' = $1",
        )
        .bind(&instance_code)
        .bind(&record)
        .execute(pool)
        .await;
    }
    record
}

pub fn get_cached_approval_status(state: &LarkPluginState, instance_code: &str) -> Option<Value> {
    state
        .approval_statuses
        .get(instance_code.trim())
        .map(|entry| entry.clone())
}
