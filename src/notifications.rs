use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::Row;

use crate::LarkPluginState;
use crate::config::{
    FeishuCredentials, PLUGIN_ID, URGENT_MODE_APP, URGENT_MODE_NONE, URGENT_MODE_PHONE,
    URGENT_MODE_SMS, load_project_config, parse_project_config, resolve_effective_credentials,
    resolve_effective_site_url,
};
use crate::feishu_api::{
    MAX_CARD_QRCODE_LINKS, MarkdownCardOptions, build_markdown_card, generate_qrcode_png_bytes,
    get_tenant_access_token, reply_interactive_card, resolve_open_ids_by_emails,
    send_custom_webhook_card, send_interactive_card, send_urgent_notification, upload_feishu_image,
};
use crate::oauth::resolve_user_open_id;

#[derive(Debug, Clone)]
pub struct TaskNotificationMetadata {
    pub task_id: i64,
    pub task_name: String,
    pub workflow_name: String,
    pub project_id: Option<i64>,
    pub project_name: String,
    pub creator_username: String,
    pub duration: String,
    pub notify_enabled: bool,
    pub notify_user_ids: Vec<i64>,
    pub notify_channels: Value,
    pub execution_data: Value,
}

#[derive(Debug, Clone)]
pub struct FeishuNotificationTargets {
    pub open_ids: Vec<String>,
    pub chat_ids: Vec<String>,
    pub urgent_mode: String,
    pub thread_aggregation_enabled: bool,
    pub use_webhook: bool,
    pub webhook_url: String,
    pub webhook_secret: String,
    pub credentials: FeishuCredentials,
}

impl FeishuNotificationTargets {
    pub fn has_any_target(&self) -> bool {
        !self.open_ids.is_empty()
            || !self.chat_ids.is_empty()
            || (self.use_webhook && !self.webhook_url.is_empty())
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

fn parse_i64_list(value: Option<&Value>) -> Vec<i64> {
    let Some(items) = value.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut output = Vec::new();
    let mut seen = HashSet::new();
    for item in items {
        if let Some(number) = parse_optional_i64(Some(item)) {
            if seen.insert(number) {
                output.push(number);
            }
        }
    }
    output
}

fn format_task_duration(
    started_at: Option<DateTime<Utc>>,
    finished_at: Option<DateTime<Utc>>,
) -> String {
    let (Some(start), Some(end)) = (started_at, finished_at) else {
        return String::new();
    };
    let total_seconds = (end - start).num_seconds().max(0);
    if total_seconds < 60 {
        return format!("{total_seconds}s");
    }
    let hours = total_seconds / 3600;
    let minutes = (total_seconds % 3600) / 60;
    let seconds = total_seconds % 60;
    if hours > 0 {
        format!("{hours}h {minutes}m {seconds}s")
    } else if seconds == 0 {
        format!("{minutes}m")
    } else {
        format!("{minutes}m {seconds}s")
    }
}

fn truncate_error_summary(text: &str, max_length: usize) -> String {
    let cleaned = text.trim();
    if cleaned.chars().count() <= max_length {
        return cleaned.to_string();
    }
    let prefix: String = cleaned.chars().take(max_length.saturating_sub(3)).collect();
    format!("{}...", prefix.trim_end())
}

fn status_visuals(status: &str) -> (&'static str, &'static str, &'static str, &'static str) {
    match status.trim().to_ascii_uppercase().as_str() {
        "FINISHED" => ("✅", "执行完成", "green", "done_outlined"),
        "FAILED" => ("❌", "执行失败", "red", "close-circle_outlined"),
        "REVOKED" => ("⏹", "已撤销", "grey", "stop_outlined"),
        _ => ("📋", "状态更新", "blue", "info_outlined"),
    }
}

pub async fn load_task_notification_metadata(
    state: &LarkPluginState,
    payload: &Value,
) -> TaskNotificationMetadata {
    let task_object = payload.get("task").filter(|value| value.is_object());
    let task_id = parse_optional_i64(
        payload
            .get("task_id")
            .or_else(|| task_object.and_then(|item| item.get("id"))),
    )
    .unwrap_or_default();

    let mut metadata = TaskNotificationMetadata {
        task_id,
        task_name: payload
            .get("task_name")
            .or_else(|| task_object.and_then(|item| item.get("name")))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
        workflow_name: payload
            .get("workflow_name")
            .or_else(|| task_object.and_then(|item| item.pointer("/workflow/name")))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
        project_id: parse_optional_i64(
            payload
                .get("project_id")
                .or_else(|| task_object.and_then(|item| item.get("project_id")))
                .or_else(|| task_object.and_then(|item| item.pointer("/workflow/project_id"))),
        ),
        project_name: payload
            .get("project_name")
            .or_else(|| task_object.and_then(|item| item.pointer("/workflow/project/name")))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
        creator_username: payload
            .get("creator_username")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
        duration: payload
            .get("duration")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
        notify_enabled: payload
            .get("notify_enabled")
            .or_else(|| task_object.and_then(|item| item.get("notify_enabled")))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        notify_user_ids: parse_i64_list(
            payload
                .get("notify_user_ids")
                .or_else(|| task_object.and_then(|item| item.get("notify_user_ids"))),
        ),
        notify_channels: payload
            .get("notify_channels")
            .or_else(|| task_object.and_then(|item| item.get("notify_channels")))
            .cloned()
            .unwrap_or_else(|| json!({})),
        execution_data: payload
            .get("execution_data")
            .or_else(|| task_object.and_then(|item| item.get("execution_data")))
            .cloned()
            .unwrap_or_else(|| json!({})),
    };

    if task_id > 0 {
        if let Some(pool) = &state.pool {
            if let Ok(Some(row)) = sqlx::query(
                "SELECT t.name AS task_name, t.notify_enabled, t.notify_user_ids, t.notify_channels,
                        t.execution_data, t.started_at, t.created_at, t.finished_at,
                        w.name AS workflow_name, w.project_id::bigint AS project_id,
                        COALESCE(p.name, '') AS project_name,
                        COALESCE(NULLIF(u.first_name, ''), u.username, '') AS creator_name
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
            {
                if metadata.task_name.is_empty() {
                    metadata.task_name = row.try_get("task_name").unwrap_or_default();
                }
                if metadata.workflow_name.is_empty() {
                    metadata.workflow_name = row.try_get("workflow_name").unwrap_or_default();
                }
                if metadata.project_id.is_none() {
                    metadata.project_id = row.try_get("project_id").ok().flatten();
                }
                if metadata.project_name.is_empty() {
                    metadata.project_name = row.try_get("project_name").unwrap_or_default();
                }
                if metadata.creator_username.is_empty() {
                    metadata.creator_username = row.try_get("creator_name").unwrap_or_default();
                }
                if metadata.duration.is_empty() {
                    let started_at: Option<DateTime<Utc>> = row
                        .try_get("started_at")
                        .ok()
                        .flatten()
                        .or_else(|| row.try_get("created_at").ok().flatten());
                    let finished_at: Option<DateTime<Utc>> =
                        row.try_get("finished_at").ok().flatten();
                    metadata.duration = format_task_duration(started_at, finished_at);
                }
                if !metadata.notify_enabled && payload.get("notify_enabled").is_none() {
                    metadata.notify_enabled = row.try_get("notify_enabled").unwrap_or(false);
                }
                if metadata.notify_user_ids.is_empty() && payload.get("notify_user_ids").is_none() {
                    let db_user_ids: Value =
                        row.try_get("notify_user_ids").unwrap_or_else(|_| json!([]));
                    metadata.notify_user_ids = parse_i64_list(Some(&db_user_ids));
                }
                if metadata
                    .notify_channels
                    .as_object()
                    .is_none_or(|map| map.is_empty())
                    && payload.get("notify_channels").is_none()
                {
                    metadata.notify_channels =
                        row.try_get("notify_channels").unwrap_or_else(|_| json!({}));
                }
                if metadata
                    .execution_data
                    .as_object()
                    .is_none_or(|map| map.is_empty())
                {
                    metadata.execution_data =
                        row.try_get("execution_data").unwrap_or_else(|_| json!({}));
                }
            }
        }
    }

    if metadata.workflow_name.is_empty() {
        metadata.workflow_name = "Unknown".to_string();
    }
    if metadata.task_name.is_empty() && metadata.task_id > 0 {
        metadata.task_name = format!("Task #{}", metadata.task_id);
    }
    metadata
}

pub async fn collect_feishu_targets(
    state: &LarkPluginState,
    metadata: &TaskNotificationMetadata,
) -> FeishuNotificationTargets {
    let credentials = resolve_effective_credentials(state, metadata.project_id).await;
    let project_config = match metadata.project_id {
        Some(project_id) => load_project_config(state, project_id).await,
        None => parse_project_config(&json!({}), &json!({})),
    };

    let mut open_ids = Vec::new();
    let mut seen_open_ids = HashSet::new();
    let mut chat_ids = Vec::new();
    let mut seen_chat_ids = HashSet::new();

    let mut add_open_id = |value: &str| {
        let cleaned = value.trim();
        if !cleaned.is_empty() && seen_open_ids.insert(cleaned.to_string()) {
            open_ids.push(cleaned.to_string());
        }
    };
    let mut add_chat_id = |value: &str| {
        let cleaned = value.trim();
        if !cleaned.is_empty() && seen_chat_ids.insert(cleaned.to_string()) {
            chat_ids.push(cleaned.to_string());
        }
    };

    if metadata.notify_enabled && !metadata.notify_user_ids.is_empty() {
        if let Some(pool) = &state.pool {
            let rows = sqlx::query(
                "SELECT user_id::bigint AS user_id, external_id
                 FROM public.users_externaluseridentity
                 WHERE user_id = ANY($1) AND provider = $2 AND scope = $3 AND external_id <> ''",
            )
            .bind(&metadata.notify_user_ids)
            .bind(PLUGIN_ID)
            .bind(&credentials.identity_scope)
            .fetch_all(pool)
            .await
            .unwrap_or_default();
            let mut bound_user_ids = HashSet::new();
            for row in rows {
                let user_id: i64 = row.try_get("user_id").unwrap_or_default();
                let external_id: String = row.try_get("external_id").unwrap_or_default();
                bound_user_ids.insert(user_id);
                add_open_id(&external_id);
            }

            let missing_user_ids: Vec<i64> = metadata
                .notify_user_ids
                .iter()
                .copied()
                .filter(|user_id| !bound_user_ids.contains(user_id))
                .collect();
            if !missing_user_ids.is_empty() && credentials.auto_match_email {
                let emails: Vec<String> = sqlx::query_scalar(
                    "SELECT COALESCE(email, '') FROM public.users_user WHERE id = ANY($1) AND email <> ''",
                )
                .bind(&missing_user_ids)
                .fetch_all(pool)
                .await
                .unwrap_or_default();
                for open_id in resolve_open_ids_by_emails(state, &credentials, &emails)
                    .await
                    .into_values()
                {
                    add_open_id(&open_id);
                }
            }
        } else {
            for user_id in &metadata.notify_user_ids {
                if let Some(entry) = state
                    .bindings
                    .get(&format!("{user_id}:{}", credentials.identity_scope))
                    .or_else(|| state.bindings.get(&user_id.to_string()))
                {
                    if let Some(open_id) = entry.get("open_id").and_then(Value::as_str) {
                        add_open_id(open_id);
                    }
                }
            }
        }
    }

    let mut urgent_mode = project_config.default_urgent_mode.clone();
    let mut use_webhook = false;
    let feishu_channel = metadata
        .notify_channels
        .as_object()
        .and_then(|channels| channels.get(PLUGIN_ID))
        .and_then(Value::as_object);

    if let Some(channel) = feishu_channel {
        if channel
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            if let Some(targets) = channel.get("targets").and_then(Value::as_array) {
                for raw_target in targets {
                    let cleaned = raw_target.as_str().unwrap_or("").trim();
                    if cleaned.starts_with("oc_") {
                        add_chat_id(cleaned);
                    } else {
                        add_open_id(cleaned);
                    }
                }
            }
            if let Some(chats) = channel.get("chat_ids").and_then(Value::as_array) {
                for raw_chat in chats {
                    add_chat_id(raw_chat.as_str().unwrap_or(""));
                }
            }
            if let Some(raw_urgent) = channel.get("urgent_mode").and_then(Value::as_str) {
                let normalized = raw_urgent.trim().to_ascii_lowercase();
                if matches!(
                    normalized.as_str(),
                    URGENT_MODE_NONE | URGENT_MODE_APP | URGENT_MODE_SMS | URGENT_MODE_PHONE
                ) {
                    urgent_mode = normalized;
                }
            }
            if let Some(flag) = channel.get("use_webhook").and_then(Value::as_bool) {
                use_webhook = flag;
            } else {
                use_webhook =
                    project_config.webhook_enabled && !project_config.webhook_url.is_empty();
            }
        }
    } else if project_config.default_notify_enabled {
        for open_id in &project_config.default_notify_open_ids {
            add_open_id(open_id);
        }
        for chat_id in &project_config.default_notify_chat_ids {
            add_chat_id(chat_id);
        }
        use_webhook = project_config.webhook_enabled && !project_config.webhook_url.is_empty();
    }

    FeishuNotificationTargets {
        open_ids,
        chat_ids,
        urgent_mode,
        thread_aggregation_enabled: project_config.thread_aggregation_enabled,
        use_webhook,
        webhook_url: project_config.webhook_url,
        webhook_secret: project_config.webhook_secret,
        credentials,
    }
}

pub async fn prepare_links_with_feishu_qrcodes(
    state: &LarkPluginState,
    links: &[Value],
    credentials: &FeishuCredentials,
    access_token: Option<&str>,
) -> Vec<Value> {
    if links.is_empty() {
        return Vec::new();
    }
    let mut prepared = Vec::new();
    let mut uploaded_by_url: HashMap<String, String> = HashMap::new();
    let mut qr_uploaded_count = 0usize;
    let mut resolved_token = access_token.map(str::to_string);

    for raw_link in links {
        let Some(object) = raw_link.as_object() else {
            continue;
        };
        let url = object
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if url.is_empty() {
            continue;
        }
        let mut item = object.clone();
        item.insert("url".to_string(), Value::String(url.clone()));
        let want_qr = item
            .get("show_qrcode")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if want_qr && qr_uploaded_count < MAX_CARD_QRCODE_LINKS {
            let mut img_key = item
                .get("img_key")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if img_key.is_empty() {
                if let Some(cached_key) = uploaded_by_url.get(&url) {
                    img_key = cached_key.clone();
                } else {
                    if resolved_token.as_deref().is_none_or(str::is_empty) {
                        resolved_token = get_tenant_access_token(state, credentials, false)
                            .await
                            .ok();
                    }
                    let uploaded = match generate_qrcode_png_bytes(&url, 8, 2) {
                        Ok(png_bytes) => upload_feishu_image(
                            state,
                            credentials,
                            png_bytes,
                            "qrcode.png",
                            "message",
                            resolved_token.as_deref(),
                        )
                        .await
                        .unwrap_or_default(),
                        Err(_) => String::new(),
                    };
                    uploaded_by_url.insert(url.clone(), uploaded.clone());
                    img_key = uploaded;
                }
            }
            if !img_key.is_empty() {
                item.insert("img_key".to_string(), Value::String(img_key));
                item.insert("show_qrcode".to_string(), Value::Bool(true));
                qr_uploaded_count += 1;
            } else {
                item.insert("show_qrcode".to_string(), Value::Bool(false));
            }
        } else {
            item.insert("show_qrcode".to_string(), Value::Bool(false));
        }
        prepared.push(Value::Object(item));
    }
    prepared
}

fn is_default_task_subtitle(subtitle: &str, task_id: Option<i64>) -> bool {
    let cleaned = subtitle.trim();
    let Some(identifier) = task_id else {
        return false;
    };
    if cleaned.is_empty() {
        return false;
    }
    let suffix = format!("任务 #{identifier}");
    cleaned == suffix || cleaned.ends_with(&format!(" · {suffix}"))
}

pub fn build_terminal_notification_card(
    payload: &Value,
    detail_url: &str,
    links_override: Option<Vec<Value>>,
    is_test: bool,
) -> Value {
    let status = payload
        .get("status")
        .or_else(|| payload.get("final_status"))
        .and_then(Value::as_str)
        .unwrap_or("FINISHED");
    let (emoji, default_status_label, default_color, default_icon) = status_visuals(status);
    let task_id = parse_optional_i64(payload.get("task_id"));

    let card_title = payload
        .get("card_title")
        .or_else(|| payload.get("title"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| {
            payload
                .get("workflow_name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty() && *value != "Unknown")
                .map(str::to_string)
        })
        .unwrap_or_else(|| format!("{emoji} 任务{default_status_label}"));

    let raw_subtitle = payload
        .get("card_subtitle")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let card_subtitle = if is_default_task_subtitle(raw_subtitle, task_id) {
        String::new()
    } else {
        raw_subtitle.to_string()
    };

    let status_tag = payload
        .get("status_tag")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(default_status_label)
        .to_string();
    let status_tag_color = payload
        .get("status_tag_color")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(default_color)
        .to_string();
    let icon_token = payload
        .get("icon_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(default_icon)
        .to_string();
    let card_color = payload
        .get("card_color")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(default_color)
        .to_string();

    let message = payload
        .get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            let task_name = payload
                .get("task_name")
                .and_then(Value::as_str)
                .unwrap_or("");
            let workflow_name = payload
                .get("workflow_name")
                .and_then(Value::as_str)
                .unwrap_or("Unknown");
            format!(
                "{emoji} **任务{default_status_label}**\n\n**任务名称**: {task_name}\n**工作流**: {workflow_name}\n**状态**: {default_status_label}"
            )
        });
    let error_summary = payload
        .get("error_summary")
        .or_else(|| payload.get("error"))
        .and_then(Value::as_str)
        .map(|text| truncate_error_summary(text, 800))
        .unwrap_or_default();
    let include_detail_button = payload
        .get("include_detail_button")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let is_structured = payload.get("mode").and_then(Value::as_str) == Some("structured");
    let tags = if is_structured {
        payload.get("tags").and_then(Value::as_array).cloned()
    } else {
        None
    };
    let fields = if is_structured {
        payload.get("fields").and_then(Value::as_array).cloned()
    } else {
        None
    };
    let extra_content = if is_structured {
        payload
            .get("extra_message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    } else {
        String::new()
    };

    let summary_parts: Vec<&str> = [card_title.as_str(), status_tag.as_str()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect();
    let mut summary_text = summary_parts.join(" · ");
    if is_test && !summary_text.is_empty() {
        summary_text = format!("【预览】{summary_text}");
    }

    let creator_username = payload
        .get("creator_username")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let duration = payload
        .get("duration")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let mut footer_parts = Vec::new();
    if is_test {
        footer_parts.push("预览".to_string());
    }
    if let Some(identifier) = task_id {
        footer_parts.push(format!("#{identifier}"));
    }
    if !creator_username.is_empty() {
        footer_parts.push(creator_username.to_string());
    }
    if !duration.is_empty() {
        footer_parts.push(duration.to_string());
    }

    let links = links_override.unwrap_or_else(|| {
        payload
            .get("links")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    });

    build_markdown_card(&MarkdownCardOptions {
        title: card_title,
        content: message,
        template: card_color,
        detail_url: detail_url.to_string(),
        detail_button_text: "查看详情".to_string(),
        subtitle: card_subtitle,
        status_tag,
        status_tag_color,
        icon_token,
        summary: summary_text,
        tags,
        fields,
        extra_content,
        links,
        error_summary,
        footer_left: footer_parts.join(" · "),
        footer_right: String::new(),
        include_detail_button,
        width_mode: "compact".to_string(),
        ..MarkdownCardOptions::default()
    })
}

pub struct ManualInterventionCardInput<'a> {
    pub task_id: i64,
    pub project_id: Option<i64>,
    pub backend_node_id: &'a str,
    pub title: &'a str,
    pub message: &'a str,
    pub card_color: &'a str,
    pub can_retry: bool,
    pub can_skip: bool,
    pub can_revoke: bool,
    pub error_summary: &'a str,
    pub detail_url: &'a str,
    pub include_interactive_actions: bool,
}

pub fn build_manual_intervention_card(input: &ManualInterventionCardInput<'_>) -> Value {
    let mut elements = vec![json!({ "tag": "markdown", "content": input.message })];
    if !input.error_summary.trim().is_empty() {
        elements.push(json!({
            "tag": "collapsible_panel",
            "expanded": false,
            "header": {
                "title": { "tag": "plain_text", "content": "失败节点错误摘要（点击展开）" }
            },
            "border": { "color": "red" },
            "elements": [{
                "tag": "markdown",
                "content": format!("```\n{}\n```", input.error_summary.trim())
            }]
        }));
    }

    let mut action_buttons = Vec::new();
    if input.include_interactive_actions {
        let make_value = |intervention_action: &str| {
            json!({
                "action_type": "feishu_task_intervention",
                "task_id": input.task_id,
                "project_id": input.project_id,
                "backend_node_id": input.backend_node_id,
                "card_title": input.title,
                "card_message": input.message,
                "detail_url": input.detail_url,
                "intervention_action": intervention_action
            })
        };
        if input.can_retry {
            action_buttons.push(json!({
                "tag": "button",
                "text": { "tag": "plain_text", "content": "重试节点" },
                "type": "primary",
                "behaviors": [{ "type": "callback", "value": make_value("retry") }]
            }));
        }
        if input.can_skip {
            action_buttons.push(json!({
                "tag": "button",
                "text": { "tag": "plain_text", "content": "跳过节点" },
                "type": "default",
                "behaviors": [{ "type": "callback", "value": make_value("skip") }]
            }));
        }
        if input.can_revoke {
            action_buttons.push(json!({
                "tag": "button",
                "text": { "tag": "plain_text", "content": "终止任务" },
                "type": "danger",
                "behaviors": [{ "type": "callback", "value": make_value("revoke") }]
            }));
        }
    }

    if !input.detail_url.trim().is_empty() {
        action_buttons.push(json!({
            "tag": "button",
            "text": { "tag": "plain_text", "content": "查看任务详情" },
            "type": "default",
            "behaviors": [{ "type": "open_url", "default_url": input.detail_url.trim() }]
        }));
    }

    if !action_buttons.is_empty() {
        elements.push(json!({ "tag": "hr" }));
        elements.extend(action_buttons);
    }

    let template = if input.card_color.trim().is_empty() {
        "orange"
    } else {
        input.card_color.trim()
    };

    json!({
        "schema": "2.0",
        "config": { "update_multi": true, "width_mode": "fill" },
        "header": {
            "title": { "tag": "plain_text", "content": input.title },
            "template": template
        },
        "body": { "elements": elements }
    })
}

pub struct WaitingApprovalCardInput<'a> {
    pub task_id: i64,
    pub project_id: Option<i64>,
    pub backend_node_id: &'a str,
    pub task_name: &'a str,
    pub workflow_name: &'a str,
    pub approval_title: &'a str,
    pub instructions: &'a str,
    pub detail_url: &'a str,
    pub include_interactive_actions: bool,
}

pub fn build_waiting_approval_card(input: &WaitingApprovalCardInput<'_>) -> Value {
    let clean_approval_title = if input.approval_title.trim().is_empty() {
        "人工确认卡点"
    } else {
        input.approval_title.trim()
    };
    let title = format!("🛡️ 待人工确认：{clean_approval_title}");
    let mut lines = vec![
        format!("**工作流**：{}", input.workflow_name),
        format!("**任务**：{} (#{})", input.task_name, input.task_id),
    ];
    if !input.instructions.trim().is_empty() {
        lines.push(format!("**核对说明**：\n{}", input.instructions.trim()));
    }
    let content = lines.join("\n");

    let mut elements = vec![json!({ "tag": "markdown", "content": content })];
    if input.include_interactive_actions {
        let make_value = |gate_action: &str| {
            json!({
                "action_type": "feishu_manual_approval_gate",
                "task_id": input.task_id,
                "project_id": input.project_id,
                "backend_node_id": input.backend_node_id,
                "card_title": title,
                "card_message": content,
                "detail_url": input.detail_url,
                "gate_action": gate_action
            })
        };
        elements.push(json!({ "tag": "hr" }));
        elements.push(json!({
            "tag": "form",
            "name": "manual_approval_form",
            "elements": [
                {
                    "tag": "input",
                    "name": "comment",
                    "placeholder": { "tag": "plain_text", "content": "可选：填写审批备注或驳回原因" },
                    "width": "fill"
                },
                {
                    "tag": "button",
                    "name": "approve_button",
                    "text": { "tag": "plain_text", "content": "批准放行" },
                    "type": "primary",
                    "form_action_type": "submit",
                    "behaviors": [{ "type": "callback", "value": make_value("approve") }]
                },
                {
                    "tag": "button",
                    "name": "reject_button",
                    "text": { "tag": "plain_text", "content": "驳回" },
                    "type": "danger",
                    "form_action_type": "submit",
                    "behaviors": [{ "type": "callback", "value": make_value("reject") }]
                }
            ]
        }));
    }

    if !input.detail_url.trim().is_empty() {
        elements.push(json!({
            "tag": "button",
            "text": { "tag": "plain_text", "content": "查看任务详情" },
            "type": "default",
            "behaviors": [{ "type": "open_url", "default_url": input.detail_url.trim() }]
        }));
    }

    json!({
        "schema": "2.0",
        "config": { "update_multi": true, "width_mode": "fill" },
        "header": {
            "title": { "tag": "plain_text", "content": title },
            "template": "orange"
        },
        "body": { "elements": elements }
    })
}

pub fn build_waiting_interaction_card(
    task_id: i64,
    task_name: &str,
    workflow_name: &str,
    node_title: &str,
    summary: &str,
    chat_full_url: &str,
    detail_url: &str,
) -> Value {
    let clean_node_title = if node_title.trim().is_empty() {
        "AI Agent 节点"
    } else {
        node_title.trim()
    };
    let title = format!("🤖 待人工多轮对话确认：{clean_node_title}");
    let mut lines = vec![
        format!("**工作流**：{workflow_name}"),
        format!("**任务**：{task_name} (#{task_id})"),
        "**等待说明**：AI 节点已暂停等待确认，最多等待 5 分钟（超时将按节点策略自动处理）。".to_string(),
    ];
    if !summary.trim().is_empty() {
        lines.push(format!("**AI 待决策摘要**：\n{}", summary.trim()));
    }
    let content = lines.join("\n");

    let mut elements = vec![json!({ "tag": "markdown", "content": content })];
    let mut buttons = Vec::new();
    if !chat_full_url.trim().is_empty() {
        buttons.push(json!({
            "tag": "button",
            "text": { "tag": "plain_text", "content": "打开多轮对话确认" },
            "type": "primary",
            "behaviors": [{ "type": "open_url", "default_url": chat_full_url.trim() }]
        }));
    }
    if !detail_url.trim().is_empty() {
        buttons.push(json!({
            "tag": "button",
            "text": { "tag": "plain_text", "content": "查看任务详情" },
            "type": "default",
            "behaviors": [{ "type": "open_url", "default_url": detail_url.trim() }]
        }));
    }
    if !buttons.is_empty() {
        elements.push(json!({ "tag": "hr" }));
        elements.extend(buttons);
    }

    json!({
        "schema": "2.0",
        "config": { "update_multi": true, "width_mode": "fill" },
        "header": {
            "title": { "tag": "plain_text", "content": title },
            "template": "orange"
        },
        "body": { "elements": elements }
    })
}

pub async fn deliver_cards(
    state: &LarkPluginState,
    task_id: i64,
    card: &Value,
    webhook_card: Option<&Value>,
    targets: &FeishuNotificationTargets,
    should_urgent: bool,
) -> Value {
    let mut delivered_count = 0usize;
    let mut urgent_count = 0usize;
    let mut webhook_sent = false;
    let mut errors: Vec<String> = Vec::new();

    if !targets.open_ids.is_empty() || !targets.chat_ids.is_empty() {
        match get_tenant_access_token(state, &targets.credentials, false).await {
            Ok(access_token) => {
                let mut thread_map = if targets.thread_aggregation_enabled && task_id > 0 {
                    state
                        .task_threads
                        .get(&task_id)
                        .map(|entry| entry.clone())
                        .unwrap_or_default()
                } else {
                    HashMap::new()
                };
                let mut thread_dirty = false;

                let mut delivery_targets: Vec<(&str, &str, Vec<String>)> = Vec::new();
                for open_id in &targets.open_ids {
                    delivery_targets.push(("open_id", open_id.as_str(), vec![open_id.clone()]));
                }
                for chat_id in &targets.chat_ids {
                    delivery_targets.push(("chat_id", chat_id.as_str(), targets.open_ids.clone()));
                }

                for (receive_id_type, receive_id, urgent_open_ids) in delivery_targets {
                    let target_key = format!("{receive_id_type}:{receive_id}");
                    let parent_message_id = if targets.thread_aggregation_enabled {
                        thread_map.get(&target_key).cloned().unwrap_or_default()
                    } else {
                        String::new()
                    };

                    let mut response_data: Option<Value> = None;
                    if !parent_message_id.is_empty() {
                        if let Ok(replied) = reply_interactive_card(
                            state,
                            &targets.credentials,
                            &parent_message_id,
                            card,
                            true,
                            None,
                            Some(&access_token),
                        )
                        .await
                        {
                            response_data = Some(replied);
                        }
                    }

                    if response_data.is_none() {
                        match send_interactive_card(
                            state,
                            &targets.credentials,
                            receive_id_type,
                            receive_id,
                            card,
                            None,
                            Some(&access_token),
                        )
                        .await
                        {
                            Ok(sent) => {
                                let created_id = sent
                                    .get("message_id")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .trim()
                                    .to_string();
                                if targets.thread_aggregation_enabled
                                    && !created_id.is_empty()
                                    && parent_message_id.is_empty()
                                {
                                    thread_map.insert(target_key.clone(), created_id);
                                    thread_dirty = true;
                                }
                                response_data = Some(sent);
                            }
                            Err(error) => {
                                errors.push(error);
                            }
                        }
                    }

                    if let Some(sent_data) = response_data {
                        delivered_count += 1;
                        let sent_message_id = sent_data
                            .get("message_id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim();
                        if should_urgent
                            && targets.urgent_mode != URGENT_MODE_NONE
                            && !sent_message_id.is_empty()
                            && !urgent_open_ids.is_empty()
                        {
                            if send_urgent_notification(
                                state,
                                &targets.credentials,
                                sent_message_id,
                                &urgent_open_ids,
                                &targets.urgent_mode,
                                Some(&access_token),
                            )
                            .await
                            .is_ok()
                            {
                                urgent_count += 1;
                            }
                        }
                    }
                }

                if thread_dirty && task_id > 0 {
                    state.task_threads.insert(task_id, thread_map);
                }
            }
            Err(error) => {
                errors.push(error);
            }
        }
    }

    if targets.use_webhook && !targets.webhook_url.is_empty() {
        let card_for_webhook = webhook_card.unwrap_or(card);
        match send_custom_webhook_card(
            state,
            &targets.webhook_url,
            card_for_webhook,
            &targets.webhook_secret,
        )
        .await
        {
            Ok(_) => {
                webhook_sent = true;
            }
            Err(error) => {
                errors.push(error);
            }
        }
    }

    json!({
        "ok": errors.is_empty() || delivered_count > 0 || webhook_sent,
        "delivered": delivered_count,
        "urgent_sent": urgent_count,
        "webhook_sent": webhook_sent,
        "errors": errors
    })
}

async fn task_detail_url(
    state: &LarkPluginState,
    task_id: i64,
    credentials: &FeishuCredentials,
) -> String {
    if task_id <= 0 {
        return String::new();
    }
    let site_url = resolve_effective_site_url(state, credentials).await;
    if site_url.is_empty() {
        return String::new();
    }
    format!("{site_url}/tasks/{task_id}")
}

pub async fn handle_task_terminal_hook(state: &LarkPluginState, payload: &Value) -> Value {
    let metadata = load_task_notification_metadata(state, payload).await;
    let targets = collect_feishu_targets(state, &metadata).await;
    if !targets.has_any_target() {
        return json!({ "ok": true, "skipped": true, "delivered": 0 });
    }

    let final_status = payload
        .get("final_status")
        .or_else(|| payload.get("status"))
        .and_then(Value::as_str)
        .unwrap_or("FINISHED")
        .trim()
        .to_ascii_uppercase();
    let should_urgent = final_status == "FAILED";

    let mut enriched = payload.clone();
    if let Some(object) = enriched.as_object_mut() {
        object.insert("task_id".to_string(), json!(metadata.task_id));
        object.insert("status".to_string(), json!(final_status));
        object
            .entry("task_name".to_string())
            .or_insert_with(|| json!(metadata.task_name));
        object
            .entry("workflow_name".to_string())
            .or_insert_with(|| json!(metadata.workflow_name));
        object
            .entry("creator_username".to_string())
            .or_insert_with(|| json!(metadata.creator_username));
        object
            .entry("duration".to_string())
            .or_insert_with(|| json!(metadata.duration));
    }

    let raw_links = enriched
        .get("links")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let prepared_links = if raw_links
        .iter()
        .any(|item| item.get("show_qrcode").and_then(Value::as_bool).unwrap_or(false))
    {
        prepare_links_with_feishu_qrcodes(state, &raw_links, &targets.credentials, None).await
    } else {
        raw_links
    };

    let detail_url = payload
        .get("detail_url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or(task_detail_url(state, metadata.task_id, &targets.credentials).await);

    let card = build_terminal_notification_card(&enriched, &detail_url, Some(prepared_links), false);
    deliver_cards(state, metadata.task_id, &card, Some(&card), &targets, should_urgent).await
}

pub async fn handle_test_task_notify_hook(
    state: &LarkPluginState,
    payload: &Value,
    header_user_id: Option<i64>,
) -> Value {
    let project_id = parse_optional_i64(payload.get("project_id"));
    let credentials = resolve_effective_credentials(state, project_id).await;
    if credentials.app_id.is_empty() || credentials.app_secret.is_empty() {
        return json!({
            "ok": false,
            "detail": "飞书应用凭证尚未配置，请先在飞书插件配置页完成配置。"
        });
    }
    let user_id = parse_optional_i64(payload.get("user_id")).or(header_user_id);
    let mut open_id = payload
        .get("open_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if open_id.is_empty() {
        if let Some(uid) = user_id {
            open_id = resolve_user_open_id(state, uid, project_id).await;
        }
    }
    if open_id.is_empty() {
        return json!({
            "ok": false,
            "detail": "当前账号尚未绑定飞书且未能通过邮箱匹配，请先在个人设置绑定飞书账号。"
        });
    }

    let access_token = match get_tenant_access_token(state, &credentials, false).await {
        Ok(token) => token,
        Err(detail) => return json!({ "ok": false, "detail": detail }),
    };
    let card_payload = payload.get("payload").unwrap_or(payload);
    let raw_links = card_payload
        .get("links")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let prepared_links = prepare_links_with_feishu_qrcodes(
        state,
        &raw_links,
        &credentials,
        Some(&access_token),
    )
    .await;
    let task_id = parse_optional_i64(card_payload.get("task_id")).unwrap_or_default();
    let detail_url = if task_id > 0 {
        task_detail_url(state, task_id, &credentials).await
    } else {
        String::new()
    };
    let card = build_terminal_notification_card(card_payload, &detail_url, Some(prepared_links), true);
    match send_interactive_card(
        state,
        &credentials,
        "open_id",
        &open_id,
        &card,
        None,
        Some(&access_token),
    )
    .await
    {
        Ok(sent) => json!({
            "ok": true,
            "message_id": sent.get("message_id").and_then(Value::as_str).unwrap_or("").trim(),
            "open_id": open_id
        }),
        Err(detail) => json!({ "ok": false, "detail": detail }),
    }
}

pub async fn handle_task_manual_intervention_hook(
    state: &LarkPluginState,
    payload: &Value,
) -> Value {
    let metadata = load_task_notification_metadata(state, payload).await;
    let targets = collect_feishu_targets(state, &metadata).await;
    if !targets.has_any_target() {
        return json!({ "ok": true, "skipped": true, "delivered": 0 });
    }
    let failed_node_id = payload
        .get("failed_node_id")
        .or_else(|| payload.get("backend_node_id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let failed_node_name = payload
        .get("failed_node_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(if failed_node_id.is_empty() {
            "未知节点"
        } else {
            failed_node_id
        });
    let title = payload
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("❌ 节点失败，需要人工介入");
    let default_message = format!(
        "❌ **节点失败，需要人工介入**\n\n**失败节点**: {failed_node_name}\n**节点ID**: {}\n**任务名称**: {}\n**工作流**: {}\n**处理方式**: 请手动重试或跳过",
        if failed_node_id.is_empty() {
            "未知节点"
        } else {
            failed_node_id
        },
        metadata.task_name,
        metadata.workflow_name
    );
    let message = payload
        .get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(&default_message);
    let card_color = payload
        .get("card_color")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("red");
    let error_summary = payload
        .get("error_summary")
        .or_else(|| payload.get("error"))
        .and_then(Value::as_str)
        .map(|text| truncate_error_summary(text, 800))
        .unwrap_or_default();
    let capabilities = payload.get("capabilities").and_then(Value::as_object);
    let can_retry = capabilities
        .and_then(|map| map.get("can_retry"))
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let can_skip = capabilities
        .and_then(|map| map.get("can_skip"))
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let can_revoke = capabilities
        .and_then(|map| map.get("can_revoke"))
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let detail_url = payload
        .get("detail_url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or(task_detail_url(state, metadata.task_id, &targets.credentials).await);

    let card = build_manual_intervention_card(&ManualInterventionCardInput {
        task_id: metadata.task_id,
        project_id: metadata.project_id,
        backend_node_id: failed_node_id,
        title,
        message,
        card_color,
        can_retry,
        can_skip,
        can_revoke,
        error_summary: &error_summary,
        detail_url: &detail_url,
        include_interactive_actions: true,
    });
    let webhook_card = build_manual_intervention_card(&ManualInterventionCardInput {
        task_id: metadata.task_id,
        project_id: metadata.project_id,
        backend_node_id: failed_node_id,
        title,
        message,
        card_color,
        can_retry,
        can_skip,
        can_revoke,
        error_summary: &error_summary,
        detail_url: &detail_url,
        include_interactive_actions: false,
    });
    deliver_cards(
        state,
        metadata.task_id,
        &card,
        Some(&webhook_card),
        &targets,
        true,
    )
    .await
}

pub async fn handle_task_waiting_approval_hook(state: &LarkPluginState, payload: &Value) -> Value {
    let metadata = load_task_notification_metadata(state, payload).await;
    let targets = collect_feishu_targets(state, &metadata).await;
    if !targets.has_any_target() {
        return json!({ "ok": true, "skipped": true, "delivered": 0 });
    }
    let backend_node_id = payload
        .get("backend_node_id")
        .or_else(|| payload.get("node_id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let approval_title = payload
        .get("title")
        .or_else(|| payload.get("approval_title"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let instructions = payload
        .get("instructions")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let detail_url = payload
        .get("detail_url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or(task_detail_url(state, metadata.task_id, &targets.credentials).await);

    let card = build_waiting_approval_card(&WaitingApprovalCardInput {
        task_id: metadata.task_id,
        project_id: metadata.project_id,
        backend_node_id,
        task_name: &metadata.task_name,
        workflow_name: &metadata.workflow_name,
        approval_title,
        instructions,
        detail_url: &detail_url,
        include_interactive_actions: true,
    });
    let webhook_card = build_waiting_approval_card(&WaitingApprovalCardInput {
        task_id: metadata.task_id,
        project_id: metadata.project_id,
        backend_node_id,
        task_name: &metadata.task_name,
        workflow_name: &metadata.workflow_name,
        approval_title,
        instructions,
        detail_url: &detail_url,
        include_interactive_actions: false,
    });
    deliver_cards(
        state,
        metadata.task_id,
        &card,
        Some(&webhook_card),
        &targets,
        true,
    )
    .await
}

pub async fn handle_task_waiting_interaction_hook(
    state: &LarkPluginState,
    payload: &Value,
) -> Value {
    let metadata = load_task_notification_metadata(state, payload).await;
    let targets = collect_feishu_targets(state, &metadata).await;
    if !targets.has_any_target() {
        return json!({ "ok": true, "skipped": true, "delivered": 0 });
    }
    let node_title = payload
        .get("title")
        .or_else(|| payload.get("node_title"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let summary = payload
        .get("summary")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let site_url = resolve_effective_site_url(state, &targets.credentials).await;
    let detail_url = payload
        .get("detail_url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or(task_detail_url(state, metadata.task_id, &targets.credentials).await);
    let raw_chat_url = payload
        .get("chat_url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let chat_full_url = if raw_chat_url.starts_with("http://") || raw_chat_url.starts_with("https://")
    {
        raw_chat_url.to_string()
    } else if !raw_chat_url.is_empty() && !site_url.is_empty() {
        format!(
            "{}/{}",
            site_url.trim_end_matches('/'),
            raw_chat_url.trim_start_matches('/')
        )
    } else {
        String::new()
    };

    let card = build_waiting_interaction_card(
        metadata.task_id,
        &metadata.task_name,
        &metadata.workflow_name,
        node_title,
        summary,
        &chat_full_url,
        &detail_url,
    );
    deliver_cards(state, metadata.task_id, &card, Some(&card), &targets, true).await
}
