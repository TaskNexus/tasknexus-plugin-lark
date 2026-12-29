use std::sync::OnceLock;

use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::{Value, json};
use sqlx::{PgPool, Row};

use crate::LarkPluginState;
use crate::approval_v4::handle_approval_status_event;
use crate::config::{FeishuCredentials, resolve_effective_site_url};
use crate::feishu_api::{
    MarkdownCardOptions, build_markdown_card, invalidate_chats_cache, reply_interactive_card,
    send_interactive_card, update_card_message,
};
use crate::issue_jwt_pair;
use crate::oauth::{PlatformUserSummary, find_platform_user_by_open_id};
use crate::security::{is_owner_user, verify_user_project_permission_by_id};

fn task_url_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| Regex::new(r"/tasks/(\d+)(?:[/?#]|$)").expect("任务链接正则编译失败"))
}

fn workflow_url_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(r"/workflows/(\d+)(?:[/?#]|$)").expect("工作流链接正则编译失败")
    })
}

fn at_mention_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| Regex::new(r"@_user_\d+\s*").expect("提及正则编译失败"))
}

fn status_label(status: &str) -> &'static str {
    match status.trim().to_ascii_uppercase().as_str() {
        "CREATED" => "待启动",
        "RUNNING" => "运行中",
        "PAUSED" => "已暂停",
        "FINISHED" => "已完成",
        "FAILED" => "执行失败",
        "REVOKED" => "已终止",
        _ => "未知状态",
    }
}

fn status_template(status: &str) -> &'static str {
    match status.trim().to_ascii_uppercase().as_str() {
        "CREATED" | "REVOKED" => "grey",
        "RUNNING" => "blue",
        "PAUSED" => "orange",
        "FINISHED" => "green",
        "FAILED" => "red",
        _ => "blue",
    }
}

fn parse_optional_i64(value: Option<&Value>) -> Option<i64> {
    let item = value?;
    match item {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn build_resolved_action_card(
    title: &str,
    message: &str,
    status_line: &str,
    template: &str,
    detail_url: &str,
) -> Value {
    let combined = if message.trim().is_empty() {
        status_line.to_string()
    } else {
        format!("{message}\n\n---\n{status_line}")
    };
    build_markdown_card(&MarkdownCardOptions::simple(
        title.to_string(),
        combined,
        template.to_string(),
        detail_url.to_string(),
    ))
}

fn build_help_card() -> Value {
    json!({
        "schema": "2.0",
        "config": { "update_multi": true, "width_mode": "fill" },
        "header": {
            "title": { "tag": "plain_text", "content": "🤖 TaskNexus 飞书助手指令指南" },
            "template": "blue"
        },
        "body": {
            "elements": [
                {
                    "tag": "markdown",
                    "content": "支持以下常用指令（单聊直接发送，群聊请 `@机器人` 后发送）：\n- `/running`：查看你所在项目正在运行的任务\n- `/pending`：查看待人工介入的任务\n- `/task <任务ID>`：查看指定任务详情与状态\n- `/run <工作流ID>`：使用默认参数快捷启动工作流\n- `/help`：显示本帮助卡片"
                },
                { "tag": "hr" },
                {
                    "tag": "button",
                    "text": { "tag": "plain_text", "content": "运行中任务" },
                    "type": "primary",
                    "behaviors": [{
                        "type": "callback",
                        "value": { "action_type": "feishu_chatops_menu", "event_key": "running_tasks" }
                    }]
                },
                {
                    "tag": "button",
                    "text": { "tag": "plain_text", "content": "待我处理" },
                    "type": "default",
                    "behaviors": [{
                        "type": "callback",
                        "value": { "action_type": "feishu_chatops_menu", "event_key": "pending_actions" }
                    }]
                }
            ]
        }
    })
}

async fn call_host_task_endpoint(
    state: &LarkPluginState,
    user_id: i64,
    path: &str,
    body: Option<&Value>,
) -> Result<(), String> {
    if state.jwt_secret.trim().is_empty() {
        return Err("插件未配置 JWT 密钥，无法调用宿主任务控制接口。".to_string());
    }
    let (access_token, _) = issue_jwt_pair(user_id, &state.jwt_secret)?;
    let url = format!("{}{path}", state.host_url.trim_end_matches('/'));
    let mut request = state
        .http_client
        .post(&url)
        .header("Authorization", format!("Bearer {access_token}"));
    if let Some(payload) = body {
        request = request.json(payload);
    }
    let response = request
        .send()
        .await
        .map_err(|error| format!("调用宿主任务控制接口失败：{error}"))?;
    if response.status().is_success() {
        return Ok(());
    }
    let parsed: Value = response.json().await.unwrap_or_else(|_| json!({}));
    let reason = parsed
        .get("detail")
        .or_else(|| parsed.get("error"))
        .and_then(Value::as_str)
        .unwrap_or("宿主任务控制操作失败");
    Err(reason.to_string())
}

async fn load_task_permission_record(
    pool: &PgPool,
    task_id: i64,
) -> Option<(Option<i64>, Option<i64>)> {
    let row = sqlx::query(
        "SELECT w.project_id::bigint AS project_id, t.created_by_id::bigint AS created_by_id
         FROM public.tasks_taskinstance t
         LEFT JOIN public.workflows_workflowdefinition w ON w.id = t.workflow_id
         WHERE t.id = $1
         LIMIT 1",
    )
    .bind(task_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()?;
    Some((
        row.try_get("project_id").ok().flatten(),
        row.try_get("created_by_id").ok().flatten(),
    ))
}

async fn handle_task_intervention_callback(
    state: &LarkPluginState,
    action_value: &Value,
    operator_open_id: &str,
    message_id: &str,
    credentials: &FeishuCredentials,
) -> Value {
    let Some(task_id) = parse_optional_i64(action_value.get("task_id")) else {
        return json!({ "toast": { "type": "error", "content": "人工介入回调参数不完整" } });
    };
    let backend_node_id = action_value
        .get("backend_node_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let intervention_action = action_value
        .get("intervention_action")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if !matches!(intervention_action.as_str(), "retry" | "skip" | "revoke") {
        return json!({ "toast": { "type": "error", "content": "人工介入回调参数不完整" } });
    }

    let (operator_id, operator_name) = if let Some(pool) = &state.pool {
        let Some((project_id, creator_id)) = load_task_permission_record(pool, task_id).await
        else {
            return json!({ "toast": { "type": "error", "content": "目标任务不存在或已被删除" } });
        };
        let Some(user) =
            find_platform_user_by_open_id(pool, operator_open_id, &credentials.identity_scope)
                .await
        else {
            return json!({ "toast": { "type": "error", "content": "请先在 TaskNexus 绑定飞书账号后再操作任务" } });
        };
        if let Some(pid) = project_id {
            if !verify_user_project_permission_by_id(pool, user.id, pid, "task.operate", creator_id)
                .await
            {
                return json!({ "toast": { "type": "error", "content": "你无权操作该任务" } });
            }
        }
        (user.id, user.display_name())
    } else {
        match state.bindings.iter().find(|entry| {
            entry
                .value()
                .get("open_id")
                .and_then(Value::as_str)
                .is_some_and(|value| value == operator_open_id)
        }) {
            Some(entry) => {
                let uid = entry
                    .value()
                    .get("user_id")
                    .and_then(|value| parse_optional_i64(Some(value)))
                    .unwrap_or(1);
                let name = entry
                    .value()
                    .get("feishu_name")
                    .and_then(Value::as_str)
                    .unwrap_or("feishu_user")
                    .to_string();
                (uid, name)
            }
            None => {
                return json!({ "toast": { "type": "error", "content": "请先在 TaskNexus 绑定飞书账号后再操作任务" } });
            }
        }
    };

    let (action_label, result_template, call_result) = match intervention_action.as_str() {
        "retry" => (
            "重试节点",
            "green",
            call_host_task_endpoint(
                state,
                operator_id,
                &format!("/api/tasks/{task_id}/node_retry"),
                Some(&json!({ "node_id": backend_node_id })),
            )
            .await,
        ),
        "skip" => (
            "跳过节点",
            "blue",
            call_host_task_endpoint(
                state,
                operator_id,
                &format!("/api/tasks/{task_id}/node_skip"),
                Some(&json!({ "node_id": backend_node_id })),
            )
            .await,
        ),
        _ => (
            "终止任务",
            "red",
            call_host_task_endpoint(state, operator_id, &format!("/api/tasks/{task_id}/revoke"), None)
                .await,
        ),
    };

    if let Err(error_message) = call_result {
        return json!({ "toast": { "type": "error", "content": error_message } });
    }

    let card_title = action_value
        .get("card_title")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("任务 #{task_id} 人工介入"));
    let card_message = action_value
        .get("card_message")
        .and_then(Value::as_str)
        .unwrap_or("");
    let detail_url = action_value
        .get("detail_url")
        .and_then(Value::as_str)
        .unwrap_or("");
    let result_card = build_resolved_action_card(
        &card_title,
        card_message,
        &format!("**处理结果**：✅ 已由 **{operator_name}** 执行「{action_label}」"),
        result_template,
        detail_url,
    );
    if !message_id.is_empty() {
        let _ = update_card_message(state, credentials, message_id, &result_card).await;
    }
    json!({
        "toast": { "type": "success", "content": format!("已执行{action_label}") },
        "card": { "type": "raw", "data": result_card }
    })
}

async fn handle_manual_approval_gate_callback(
    state: &LarkPluginState,
    action_value: &Value,
    form_value: &Value,
    operator_open_id: &str,
    message_id: &str,
    credentials: &FeishuCredentials,
) -> Value {
    let Some(task_id) = parse_optional_i64(action_value.get("task_id")) else {
        return json!({ "toast": { "type": "error", "content": "人工确认卡点回调参数不完整" } });
    };
    let backend_node_id = action_value
        .get("backend_node_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let gate_action = action_value
        .get("gate_action")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if backend_node_id.is_empty() || !matches!(gate_action.as_str(), "approve" | "reject") {
        return json!({ "toast": { "type": "error", "content": "人工确认卡点回调参数不完整" } });
    }

    let (operator_id, operator_name) = if let Some(pool) = &state.pool {
        let Some((project_id, creator_id)) = load_task_permission_record(pool, task_id).await
        else {
            return json!({ "toast": { "type": "error", "content": "目标任务不存在或已被删除" } });
        };
        let Some(user) =
            find_platform_user_by_open_id(pool, operator_open_id, &credentials.identity_scope)
                .await
        else {
            return json!({ "toast": { "type": "error", "content": "请先在 TaskNexus 绑定飞书账号后再执行审批" } });
        };
        if let Some(pid) = project_id {
            if !verify_user_project_permission_by_id(pool, user.id, pid, "task.operate", creator_id)
                .await
            {
                return json!({ "toast": { "type": "error", "content": "你无权审批该任务" } });
            }
        }
        (user.id, user.display_name())
    } else {
        match state.bindings.iter().find(|entry| {
            entry
                .value()
                .get("open_id")
                .and_then(Value::as_str)
                .is_some_and(|value| value == operator_open_id)
        }) {
            Some(entry) => {
                let uid = entry
                    .value()
                    .get("user_id")
                    .and_then(|value| parse_optional_i64(Some(value)))
                    .unwrap_or(1);
                let name = entry
                    .value()
                    .get("feishu_name")
                    .and_then(Value::as_str)
                    .unwrap_or("feishu_user")
                    .to_string();
                (uid, name)
            }
            None => {
                return json!({ "toast": { "type": "error", "content": "请先在 TaskNexus 绑定飞书账号后再执行审批" } });
            }
        }
    };

    let comment = form_value
        .get("comment")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if let Err(error_message) = call_host_task_endpoint(
        state,
        operator_id,
        &format!("/api/tasks/{task_id}/node_approval"),
        Some(&json!({
            "node_id": backend_node_id,
            "action": gate_action,
            "comment": comment,
            "form_data": form_value
        })),
    )
    .await
    {
        return json!({ "toast": { "type": "error", "content": error_message } });
    }

    let approved = gate_action == "approve";
    let status_text = if approved {
        "✅ 已批准放行"
    } else {
        "❌ 已驳回"
    };
    let mut status_lines = vec![
        format!("**审批结果**：{status_text}"),
        format!("**审批人**：{operator_name}"),
    ];
    if !comment.is_empty() {
        status_lines.push(format!("**审批备注**：{comment}"));
    }

    let card_title = action_value
        .get("card_title")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("任务 #{task_id} 人工确认"));
    let card_message = action_value
        .get("card_message")
        .and_then(Value::as_str)
        .unwrap_or("");
    let detail_url = action_value
        .get("detail_url")
        .and_then(Value::as_str)
        .unwrap_or("");
    let result_card = build_resolved_action_card(
        &card_title,
        card_message,
        &status_lines.join("\n"),
        if approved { "green" } else { "red" },
        detail_url,
    );
    if !message_id.is_empty() {
        let _ = update_card_message(state, credentials, message_id, &result_card).await;
    }
    json!({
        "toast": { "type": "success", "content": if approved { "已批准放行" } else { "已驳回" } },
        "card": { "type": "raw", "data": result_card }
    })
}

async fn load_task_summary_for_preview(
    pool: &PgPool,
    task_id: i64,
) -> Option<(i64, String, String, Option<i64>, String, String, String, DateTime<Utc>, Value)> {
    let row = sqlx::query(
        "SELECT t.id::bigint AS id, t.name, t.status, w.project_id::bigint AS project_id,
                COALESCE(p.name, '-') AS project_name, COALESCE(w.name, '-') AS workflow_name,
                COALESCE(NULLIF(u.first_name, ''), u.username, 'Open API') AS creator_name,
                t.created_at, COALESCE(t.execution_data, '{}'::jsonb) AS execution_data
         FROM public.tasks_taskinstance t
         LEFT JOIN public.workflows_workflowdefinition w ON w.id = t.workflow_id
         LEFT JOIN public.projects_project p ON p.id = w.project_id
         LEFT JOIN public.users_user u ON u.id = t.created_by_id
         WHERE t.id = $1
         LIMIT 1",
    )
    .bind(task_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()?;
    Some((
        row.try_get("id").unwrap_or_default(),
        row.try_get("name").unwrap_or_default(),
        row.try_get("status").unwrap_or_default(),
        row.try_get("project_id").ok().flatten(),
        row.try_get("project_name").unwrap_or_else(|_| "-".to_string()),
        row.try_get("workflow_name").unwrap_or_else(|_| "-".to_string()),
        row.try_get("creator_name").unwrap_or_else(|_| "Open API".to_string()),
        row.try_get::<DateTime<Utc>, _>("created_at")
            .unwrap_or_else(|_| Utc::now()),
        row.try_get("execution_data").unwrap_or_else(|_| json!({})),
    ))
}

fn format_task_summary_markdown(
    project_name: &str,
    workflow_name: &str,
    status: &str,
    creator_name: &str,
    created_at: DateTime<Utc>,
    execution_data: &Value,
) -> String {
    let mut lines = vec![
        format!("**所属项目**：{project_name}"),
        format!("**工作流**：{workflow_name}"),
        format!("**当前状态**：{}", status_label(status)),
        format!("**创建人**：{creator_name}"),
        format!("**创建时间**：{}", created_at.format("%Y-%m-%d %H:%M:%S")),
    ];
    if execution_data.pointer("/manual_intervention/status").and_then(Value::as_str)
        == Some("waiting")
    {
        lines.push("**待处理提醒**：⚠️ 当前存在失败节点等待人工介入".to_string());
    }
    lines.join("\n")
}

async fn handle_url_preview_event(
    state: &LarkPluginState,
    url: &str,
    operator_open_id: &str,
    credentials: &FeishuCredentials,
) -> Value {
    if !credentials.url_preview_enabled || url.trim().is_empty() {
        return json!({});
    }
    let Some(pool) = &state.pool else {
        return json!({});
    };
    let Some(user) =
        find_platform_user_by_open_id(pool, operator_open_id, &credentials.identity_scope).await
    else {
        return json!({});
    };
    let normalized_url = url.trim();

    if let Some(captures) = task_url_regex().captures(normalized_url) {
        if let Some(task_id) = captures.get(1).and_then(|item| item.as_str().parse::<i64>().ok()) {
            let Some((
                id,
                name,
                status,
                project_id,
                project_name,
                workflow_name,
                creator_name,
                created_at,
                execution_data,
            )) = load_task_summary_for_preview(pool, task_id).await
            else {
                return json!({});
            };
            if let Some(pid) = project_id {
                if !verify_user_project_permission_by_id(pool, user.id, pid, "project.view", None)
                    .await
                {
                    return json!({});
                }
            }
            let card = build_markdown_card(&MarkdownCardOptions {
                title: format!("任务 #{id} · {name}"),
                content: format_task_summary_markdown(
                    &project_name,
                    &workflow_name,
                    &status,
                    &creator_name,
                    created_at,
                    &execution_data,
                ),
                template: status_template(&status).to_string(),
                detail_url: normalized_url.to_string(),
                detail_button_text: "打开任务详情".to_string(),
                include_detail_button: true,
                width_mode: "compact".to_string(),
                ..MarkdownCardOptions::default()
            });
            return json!({
                "inline": {
                    "title": format!("[{}] 任务 #{id} {name}", status_label(&status)),
                    "url": normalized_url
                },
                "card": { "type": "raw", "data": card }
            });
        }
    }

    if let Some(captures) = workflow_url_regex().captures(normalized_url) {
        if let Some(workflow_id) = captures
            .get(1)
            .and_then(|item| item.as_str().parse::<i64>().ok())
        {
            let Ok(Some(row)) = sqlx::query(
                "SELECT w.id::bigint AS id, w.name, COALESCE(w.description, '') AS description,
                        w.project_id::bigint AS project_id, COALESCE(p.name, '-') AS project_name
                 FROM public.workflows_workflowdefinition w
                 LEFT JOIN public.projects_project p ON p.id = w.project_id
                 WHERE w.id = $1
                 LIMIT 1",
            )
            .bind(workflow_id)
            .fetch_optional(pool)
            .await
            else {
                return json!({});
            };
            let project_id: Option<i64> = row.try_get("project_id").ok().flatten();
            if let Some(pid) = project_id {
                if !verify_user_project_permission_by_id(pool, user.id, pid, "project.view", None)
                    .await
                {
                    return json!({});
                }
            }
            let id: i64 = row.try_get("id").unwrap_or_default();
            let name: String = row.try_get("name").unwrap_or_default();
            let project_name: String = row.try_get("project_name").unwrap_or_else(|_| "-".to_string());
            let raw_description: String = row.try_get("description").unwrap_or_default();
            let description = if raw_description.trim().is_empty() {
                "无描述"
            } else {
                raw_description.trim()
            };
            let card = build_markdown_card(&MarkdownCardOptions {
                title: format!("工作流 #{id} · {name}"),
                content: format!("**所属项目**：{project_name}\n**说明**：{description}"),
                template: "blue".to_string(),
                detail_url: normalized_url.to_string(),
                detail_button_text: "查看工作流".to_string(),
                include_detail_button: true,
                width_mode: "compact".to_string(),
                ..MarkdownCardOptions::default()
            });
            return json!({
                "inline": {
                    "title": format!("工作流 · {name}"),
                    "url": normalized_url
                },
                "card": { "type": "raw", "data": card }
            });
        }
    }

    json!({})
}

async fn build_running_tasks_card(
    state: &LarkPluginState,
    pool: &PgPool,
    user: &PlatformUserSummary,
    credentials: &FeishuCredentials,
    pending_only: bool,
) -> Value {
    let site_url = resolve_effective_site_url(state, credentials).await;
    let project_ids: Vec<i64> = if is_owner_user(pool, user.id, &user.platform_role).await {
        sqlx::query_scalar("SELECT id::bigint FROM public.projects_project")
            .fetch_all(pool)
            .await
            .unwrap_or_default()
    } else {
        sqlx::query_scalar(
            "SELECT DISTINCT project_id::bigint FROM public.projects_projectmember WHERE user_id = $1",
        )
        .bind(user.id)
        .fetch_all(pool)
        .await
        .unwrap_or_default()
    };
    if project_ids.is_empty() {
        return build_markdown_card(&MarkdownCardOptions::simple(
            if pending_only {
                "待处理任务".to_string()
            } else {
                "运行中任务".to_string()
            },
            "当前账号暂无可访问的项目。".to_string(),
            "grey".to_string(),
            String::new(),
        ));
    }

    let rows = sqlx::query(
        "SELECT t.id::bigint AS id, t.name, COALESCE(p.name, '-') AS project_name,
                COALESCE(t.execution_data, '{}'::jsonb) AS execution_data
         FROM public.tasks_taskinstance t
         JOIN public.workflows_workflowdefinition w ON w.id = t.workflow_id
         LEFT JOIN public.projects_project p ON p.id = w.project_id
         WHERE w.project_id = ANY($1) AND t.status = 'RUNNING'
         ORDER BY t.created_at DESC
         LIMIT 20",
    )
    .bind(&project_ids)
    .fetch_all(pool)
    .await
    .unwrap_or_default();

    let mut matched_tasks: Vec<(i64, String, String)> = Vec::new();
    for row in rows {
        let execution_data: Value = row.try_get("execution_data").unwrap_or_else(|_| json!({}));
        if pending_only
            && execution_data
                .pointer("/manual_intervention/status")
                .and_then(Value::as_str)
                != Some("waiting")
        {
            continue;
        }
        matched_tasks.push((
            row.try_get("id").unwrap_or_default(),
            row.try_get("name").unwrap_or_default(),
            row.try_get("project_name").unwrap_or_else(|_| "-".to_string()),
        ));
    }

    let title = if pending_only {
        "⚠️ 待人工介入任务"
    } else {
        "🚀 当前运行中任务"
    };
    if matched_tasks.is_empty() {
        return build_markdown_card(&MarkdownCardOptions::simple(
            title.to_string(),
            "当前没有符合条件的任务。".to_string(),
            if pending_only { "green" } else { "grey" }.to_string(),
            String::new(),
        ));
    }

    let lines: Vec<String> = matched_tasks
        .iter()
        .take(10)
        .map(|(id, name, project_name)| {
            let link_text = if site_url.is_empty() {
                name.clone()
            } else {
                format!("[{name}]({site_url}/tasks/{id})")
            };
            format!("- `#{id}` {link_text}（{project_name}）")
        })
        .collect();
    build_markdown_card(&MarkdownCardOptions::simple(
        format!("{title}（共 {} 项）", matched_tasks.len()),
        lines.join("\n"),
        if pending_only { "orange" } else { "blue" }.to_string(),
        String::new(),
    ))
}

async fn execute_chatops_command(
    state: &LarkPluginState,
    command_text: &str,
    sender_open_id: &str,
    credentials: &FeishuCredentials,
) -> Option<Value> {
    let cleaned = at_mention_regex().replace_all(command_text, "");
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parts: Vec<&str> = trimmed.split_whitespace().collect();
    let verb = parts[0].to_ascii_lowercase();

    if matches!(verb.as_str(), "/help" | "help" | "帮助") {
        return Some(build_help_card());
    }
    if !matches!(verb.as_str(), "/running" | "/pending" | "/task" | "/status" | "/run") {
        return None;
    }
    let Some(pool) = &state.pool else {
        return Some(build_markdown_card(&MarkdownCardOptions::simple(
            "尚未绑定 TaskNexus 账号".to_string(),
            "请先在 TaskNexus「个人设置 → 飞书账号」完成绑定，再使用飞书机器人指令。".to_string(),
            "orange".to_string(),
            String::new(),
        )));
    };
    let Some(user) =
        find_platform_user_by_open_id(pool, sender_open_id, &credentials.identity_scope).await
    else {
        return Some(build_markdown_card(&MarkdownCardOptions::simple(
            "尚未绑定 TaskNexus 账号".to_string(),
            "请先在 TaskNexus「个人设置 → 飞书账号」完成绑定，再使用飞书机器人指令。".to_string(),
            "orange".to_string(),
            String::new(),
        )));
    };

    if verb == "/running" {
        return Some(build_running_tasks_card(state, pool, &user, credentials, false).await);
    }
    if verb == "/pending" {
        return Some(build_running_tasks_card(state, pool, &user, credentials, true).await);
    }
    if verb == "/task" || verb == "/status" {
        let Some(task_id) = parts.get(1).and_then(|value| value.parse::<i64>().ok()) else {
            return Some(build_markdown_card(&MarkdownCardOptions::simple(
                "指令参数格式错误".to_string(),
                "请使用 `/task <任务ID>`，例如 `/task 128`。".to_string(),
                "orange".to_string(),
                String::new(),
            )));
        };
        let Some((
            id,
            name,
            status,
            project_id,
            project_name,
            workflow_name,
            creator_name,
            created_at,
            execution_data,
        )) = load_task_summary_for_preview(pool, task_id).await
        else {
            return Some(build_markdown_card(&MarkdownCardOptions::simple(
                format!("任务 #{task_id} 不存在"),
                "未找到对应的任务记录。".to_string(),
                "red".to_string(),
                String::new(),
            )));
        };
        if let Some(pid) = project_id {
            if !verify_user_project_permission_by_id(pool, user.id, pid, "project.view", None).await
            {
                return Some(build_markdown_card(&MarkdownCardOptions::simple(
                    "无访问权限".to_string(),
                    format!("你无权查看任务 #{task_id}。"),
                    "red".to_string(),
                    String::new(),
                )));
            }
        }
        let site_url = resolve_effective_site_url(state, credentials).await;
        let detail_url = if site_url.is_empty() {
            String::new()
        } else {
            format!("{site_url}/tasks/{id}")
        };
        return Some(build_markdown_card(&MarkdownCardOptions::simple(
            format!("任务 #{id} · {name}"),
            format_task_summary_markdown(
                &project_name,
                &workflow_name,
                &status,
                &creator_name,
                created_at,
                &execution_data,
            ),
            status_template(&status).to_string(),
            detail_url,
        )));
    }

    if verb == "/run" {
        let Some(workflow_id) = parts.get(1).and_then(|value| value.parse::<i64>().ok()) else {
            return Some(build_markdown_card(&MarkdownCardOptions::simple(
                "指令参数格式错误".to_string(),
                "请使用 `/run <工作流ID>`，例如 `/run 12`。".to_string(),
                "orange".to_string(),
                String::new(),
            )));
        };
        let Ok(Some(row)) = sqlx::query(
            "SELECT id::bigint AS id, name, project_id::bigint AS project_id
             FROM public.workflows_workflowdefinition WHERE id = $1 LIMIT 1",
        )
        .bind(workflow_id)
        .fetch_optional(pool)
        .await
        else {
            return Some(build_markdown_card(&MarkdownCardOptions::simple(
                format!("工作流 #{workflow_id} 不存在"),
                "未找到对应的工作流定义。".to_string(),
                "red".to_string(),
                String::new(),
            )));
        };
        let workflow_name: String = row.try_get("name").unwrap_or_default();
        let project_id: Option<i64> = row.try_get("project_id").ok().flatten();
        if let Some(pid) = project_id {
            if !verify_user_project_permission_by_id(pool, user.id, pid, "task.create", None).await
            {
                return Some(build_markdown_card(&MarkdownCardOptions::simple(
                    "无触发权限".to_string(),
                    format!("你无权触发工作流「{workflow_name}」。"),
                    "red".to_string(),
                    String::new(),
                )));
            }
        }
        let start_url = format!("{}/_internal/host/tasks/start", state.host_url);
        let start_response = state
            .http_client
            .post(&start_url)
            .header("x-tasknexus-user-id", user.id.to_string())
            .json(&json!({
                "workflow_id": workflow_id,
                "name": format!("{workflow_name} (飞书快捷触发)"),
                "context": {},
                "notify_channels": {
                    "feishu": {
                        "enabled": true,
                        "targets": [sender_open_id]
                    }
                }
            }))
            .send()
            .await;
        let site_url = resolve_effective_site_url(state, credentials).await;
        match start_response {
            Ok(response) if response.status().is_success() => {
                let data: Value = response.json().await.unwrap_or_else(|_| json!({}));
                let task_id = parse_optional_i64(data.get("id").or_else(|| data.get("task_id")))
                    .unwrap_or_default();
                let detail_url = if site_url.is_empty() || task_id <= 0 {
                    String::new()
                } else {
                    format!("{site_url}/tasks/{task_id}")
                };
                return Some(build_markdown_card(&MarkdownCardOptions::simple(
                    format!("✅ 已触发工作流：{workflow_name}"),
                    format!("任务 `#{task_id}` 已开始执行，任务终态与人工介入将自动通知你。"),
                    "green".to_string(),
                    detail_url,
                )));
            }
            Ok(response) => {
                let data: Value = response.json().await.unwrap_or_else(|_| json!({}));
                let error_message = data
                    .get("detail")
                    .or_else(|| data.get("error"))
                    .and_then(Value::as_str)
                    .unwrap_or("请前往网页端补充必填参数后启动。");
                return Some(build_markdown_card(&MarkdownCardOptions::simple(
                    format!("启动工作流失败：{workflow_name}"),
                    format!("工作流启动失败：{error_message}"),
                    "red".to_string(),
                    String::new(),
                )));
            }
            Err(error) => {
                return Some(build_markdown_card(&MarkdownCardOptions::simple(
                    format!("启动工作流失败：{workflow_name}"),
                    format!("调用任务启动接口失败：{error}"),
                    "red".to_string(),
                    String::new(),
                )));
            }
        }
    }

    None
}

async fn handle_im_message_event(
    state: &LarkPluginState,
    event_body: &Value,
    credentials: &FeishuCredentials,
) {
    if !credentials.chatops_enabled {
        return;
    }
    let sender = event_body.get("sender").and_then(Value::as_object);
    let sender_type = sender
        .and_then(|map| map.get("sender_type"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if sender_type.eq_ignore_ascii_case("app") {
        return;
    }
    let sender_open_id = sender
        .and_then(|map| map.get("sender_id"))
        .and_then(|value| value.get("open_id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let message = event_body.get("message").and_then(Value::as_object);
    let message_type = message
        .and_then(|map| map.get("message_type"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if message_type != "text" || sender_open_id.is_empty() {
        return;
    }
    let raw_content = message
        .and_then(|map| map.get("content"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let text = serde_json::from_str::<Value>(raw_content)
        .ok()
        .and_then(|parsed| {
            parsed
                .get("text")
                .and_then(Value::as_str)
                .map(|value| value.trim().to_string())
        })
        .unwrap_or_else(|| raw_content.trim().to_string());
    if text.is_empty() {
        return;
    }
    let Some(card) = execute_chatops_command(state, &text, sender_open_id, credentials).await
    else {
        return;
    };
    let message_id = message
        .and_then(|map| map.get("message_id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let chat_id = message
        .and_then(|map| map.get("chat_id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if !message_id.is_empty() {
        let _ =
            reply_interactive_card(state, credentials, message_id, &card, false, None, None).await;
    } else if !chat_id.is_empty() {
        let _ = send_interactive_card(state, credentials, "chat_id", chat_id, &card, None, None)
            .await;
    } else {
        let _ = send_interactive_card(
            state,
            credentials,
            "open_id",
            sender_open_id,
            &card,
            None,
            None,
        )
        .await;
    }
}

async fn handle_bot_menu_event(
    state: &LarkPluginState,
    event_key: &str,
    operator_open_id: &str,
    credentials: &FeishuCredentials,
) {
    if !credentials.chatops_enabled || operator_open_id.trim().is_empty() {
        return;
    }
    let command = match event_key.trim().to_ascii_lowercase().as_str() {
        "running_tasks" => "/running",
        "pending_actions" => "/pending",
        _ => "/help",
    };
    if let Some(card) =
        execute_chatops_command(state, command, operator_open_id.trim(), credentials).await
    {
        let _ = send_interactive_card(
            state,
            credentials,
            "open_id",
            operator_open_id.trim(),
            &card,
            None,
            None,
        )
        .await;
    }
}

async fn handle_bot_p2p_entered_event(
    state: &LarkPluginState,
    operator_open_id: &str,
    credentials: &FeishuCredentials,
) {
    if !credentials.chatops_enabled || operator_open_id.trim().is_empty() {
        return;
    }
    let card = build_help_card();
    let _ = send_interactive_card(
        state,
        credentials,
        "open_id",
        operator_open_id.trim(),
        &card,
        None,
        None,
    )
    .await;
}

pub async fn dispatch_feishu_callback_or_event(
    state: &LarkPluginState,
    body: &Value,
    credentials: &FeishuCredentials,
) -> Value {
    if let Some(challenge) = body
        .get("challenge")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
    {
        return json!({ "challenge": challenge });
    }

    let event_type = body
        .pointer("/header/event_type")
        .or_else(|| body.get("type"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let event_body = body
        .get("event")
        .filter(|value| value.is_object())
        .unwrap_or(body);

    if event_type == "url.preview.get" {
        let url = event_body
            .pointer("/context/url")
            .and_then(Value::as_str)
            .unwrap_or("");
        let operator_open_id = event_body
            .pointer("/operator/open_id")
            .and_then(Value::as_str)
            .unwrap_or("");
        return handle_url_preview_event(state, url, operator_open_id, credentials).await;
    }

    if event_type == "im.message.receive_v1" {
        handle_im_message_event(state, event_body, credentials).await;
        return json!({ "ok": true });
    }

    if event_type == "application.bot.menu_v6" {
        let event_key = event_body
            .get("event_key")
            .and_then(Value::as_str)
            .unwrap_or("");
        let operator_open_id = event_body
            .pointer("/operator/operator_id/open_id")
            .and_then(Value::as_str)
            .unwrap_or("");
        handle_bot_menu_event(state, event_key, operator_open_id, credentials).await;
        return json!({ "ok": true });
    }

    if event_type == "im.chat.access_event.bot_p2p_chat_entered_v1" {
        let operator_open_id = event_body
            .pointer("/operator_id/open_id")
            .and_then(Value::as_str)
            .unwrap_or("");
        handle_bot_p2p_entered_event(state, operator_open_id, credentials).await;
        return json!({ "ok": true });
    }

    if matches!(
        event_type,
        "im.chat.member.bot.added_v1" | "im.chat.member.bot.deleted_v1"
    ) {
        invalidate_chats_cache(state, &credentials.app_id, &credentials.domain);
        return json!({ "ok": true });
    }

    if matches!(
        event_type,
        "approval.instance.status_changed_v4"
            | "approval.approval.updated_v4"
            | "approval_instance"
    ) || event_body.get("type").and_then(Value::as_str) == Some("approval_instance")
    {
        handle_approval_status_event(state, event_body).await;
        return json!({ "ok": true });
    }

    let action_data = event_body
        .get("action")
        .filter(|value| value.is_object())
        .cloned()
        .unwrap_or_else(|| json!({}));
    let action_value = action_data
        .get("value")
        .filter(|value| value.is_object())
        .cloned()
        .unwrap_or_else(|| json!({}));
    let form_value = action_data
        .get("form_value")
        .filter(|value| value.is_object())
        .cloned()
        .unwrap_or_else(|| json!({}));
    let operator_open_id = event_body
        .pointer("/operator/open_id")
        .or_else(|| action_data.get("open_id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let message_id = event_body
        .pointer("/context/open_message_id")
        .or_else(|| event_body.get("open_message_id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();

    let action_type = action_value
        .get("action_type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();

    if action_type == "feishu_task_intervention" {
        return handle_task_intervention_callback(
            state,
            &action_value,
            operator_open_id,
            message_id,
            credentials,
        )
        .await;
    }

    if action_type == "feishu_manual_approval_gate" {
        return handle_manual_approval_gate_callback(
            state,
            &action_value,
            &form_value,
            operator_open_id,
            message_id,
            credentials,
        )
        .await;
    }

    if action_type == "feishu_chatops_menu" {
        let event_key = action_value
            .get("event_key")
            .and_then(Value::as_str)
            .unwrap_or("help");
        handle_bot_menu_event(state, event_key, operator_open_id, credentials).await;
        return json!({ "toast": { "type": "info", "content": "正在获取最新信息..." } });
    }

    let node_id = action_value
        .get("node_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let node_version = action_value
        .get("node_version")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if !node_id.is_empty() && !node_version.is_empty() {
        return json!({ "toast": { "type": "success", "content": "已接收您的操作" } });
    }

    json!({ "toast": { "type": "error", "content": "回调缺少可识别的动作类型或节点参数" } })
}
