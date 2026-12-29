use std::collections::{HashMap, HashSet};

use axum::http::StatusCode;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use chrono::{Duration, Utc};
use hmac::{Hmac, Mac};
use qrcode::{Color, EcLevel, QrCode};
use serde_json::{Map, Value, json};
use sha2::Sha256;

use crate::LarkPluginState;
use crate::config::{
    FeishuCredentials, URGENT_MODE_APP, URGENT_MODE_PHONE, URGENT_MODE_SMS, build_chat_applink,
};

pub const MAX_FILE_UPLOAD_BYTES: usize = 30 * 1024 * 1024;
pub const MAX_CARD_QRCODE_LINKS: usize = 6;
pub const MAX_HEADER_TEXT_TAGS: usize = 3;
pub const MAX_QRCODE_URL_LENGTH: usize = 2048;
const COMPACT_FIELD_MAX_DISPLAY_WIDTH: usize = 20;
const CHATS_CACHE_TTL_SECONDS: i64 = 60;
const USERS_CACHE_TTL_SECONDS: i64 = 120;

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Clone, Default)]
pub struct MarkdownCardOptions {
    pub title: String,
    pub content: String,
    pub template: String,
    pub image_key: String,
    pub alt_text: String,
    pub custom_width: Option<i64>,
    pub detail_url: String,
    pub detail_button_text: String,
    pub subtitle: String,
    pub status_tag: String,
    pub status_tag_color: String,
    pub icon_token: String,
    pub summary: String,
    pub tags: Option<Vec<Value>>,
    pub fields: Option<Vec<Value>>,
    pub extra_content: String,
    pub links: Vec<Value>,
    pub buttons: Vec<Value>,
    pub error_summary: String,
    pub footer_left: String,
    pub footer_right: String,
    pub include_detail_button: bool,
    pub width_mode: String,
}

impl MarkdownCardOptions {
    pub fn simple(title: String, content: String, template: String, detail_url: String) -> Self {
        Self {
            title,
            content,
            template: if template.trim().is_empty() {
                "blue".to_string()
            } else {
                template
            },
            detail_url,
            detail_button_text: "查看详情".to_string(),
            include_detail_button: true,
            width_mode: "compact".to_string(),
            ..Self::default()
        }
    }
}

pub fn extract_avatar_url_from_value(value: Option<&Value>) -> String {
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

pub async fn get_tenant_access_token(
    state: &LarkPluginState,
    credentials: &FeishuCredentials,
    force_refresh: bool,
) -> Result<String, String> {
    if credentials.app_id.is_empty() || credentials.app_secret.is_empty() {
        return Err("飞书 App ID 或 App Secret 未配置，请在飞书插件配置页中完成配置。".to_string());
    }
    let cache_key = format!(
        "{}:{}:{}",
        credentials.domain, credentials.app_id, credentials.endpoints.open_base_url
    );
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

pub async fn fetch_bot_info(
    state: &LarkPluginState,
    credentials: &FeishuCredentials,
) -> Result<Value, String> {
    let token = get_tenant_access_token(state, credentials, true).await?;
    let response = state
        .http_client
        .get(format!("{}/bot/v3/info", credentials.endpoints.open_base_url))
        .header("Authorization", format!("Bearer {token}"))
        .send()
        .await
        .map_err(|error| format!("请求飞书机器人信息失败：{error}"))?;
    let status = response.status();
    let data: Value = response.json().await.unwrap_or_else(|_| json!({}));
    if status != StatusCode::OK || data.get("code").and_then(Value::as_i64) != Some(0) {
        let message = data.get("msg").and_then(Value::as_str).unwrap_or("未知错误");
        return Err(format!(
            "获取飞书机器人信息失败（请确认应用已启用机器人能力）：{message}"
        ));
    }
    let bot = data.get("bot").cloned().unwrap_or_else(|| json!({}));
    Ok(json!({
        "app_name": bot.get("app_name").and_then(Value::as_str).unwrap_or("").trim(),
        "avatar_url": bot.get("avatar_url").and_then(Value::as_str).unwrap_or("").trim(),
        "open_id": bot.get("open_id").and_then(Value::as_str).unwrap_or("").trim(),
        "activate_status": bot.get("activate_status").cloned().unwrap_or(Value::Null)
    }))
}

fn normalize_feishu_text_tag_color(color: &str) -> String {
    match color.trim().to_ascii_lowercase().as_str() {
        "" => "blue".to_string(),
        "grey" | "gray" => "neutral".to_string(),
        other => other.to_string(),
    }
}

fn normalize_feishu_icon_token(token: &str) -> String {
    match token.trim() {
        "close-circle_outlined" => "warning_outlined".to_string(),
        "stop_outlined" => "info_outlined".to_string(),
        other => other.to_string(),
    }
}

fn normalize_markdown_tag_colors(content: &str) -> String {
    content
        .replace("<text_tag color='grey'>", "<text_tag color='neutral'>")
        .replace("<text_tag color=\"grey\">", "<text_tag color=\"neutral\">")
        .replace("<text_tag color='gray'>", "<text_tag color='neutral'>")
        .replace("<text_tag color=\"gray\">", "<text_tag color=\"neutral\">")
}

fn estimate_display_width(text: &str) -> usize {
    text.replace('`', "")
        .trim()
        .chars()
        .map(|character| if (character as u32) < 128 { 1 } else { 2 })
        .sum()
}

fn is_compact_field(label: &str, value: &str) -> bool {
    if value.contains('\n') || value.contains("](") || value.contains("<text_tag") {
        return false;
    }
    estimate_display_width(label) + 2 + estimate_display_width(value)
        <= COMPACT_FIELD_MAX_DISPLAY_WIDTH
}

fn format_field_markdown(label: &str, value: &str) -> String {
    let normalized_value = normalize_markdown_tag_colors(value.trim());
    let trimmed_label = label.trim();
    if trimmed_label.is_empty() {
        normalized_value
    } else {
        format!("<font color='grey'>{trimmed_label}</font> {normalized_value}")
    }
}

fn build_compact_fields_elements(fields: &[Value]) -> Vec<Value> {
    let mut elements: Vec<Value> = Vec::new();
    let mut compact_buffer: Vec<(String, String)> = Vec::new();
    let mut full_buffer: Vec<String> = Vec::new();

    let flush_full = |elements: &mut Vec<Value>, full_buffer: &mut Vec<String>| {
        if !full_buffer.is_empty() {
            elements.push(json!({
                "tag": "markdown",
                "content": full_buffer.join("\n")
            }));
            full_buffer.clear();
        }
    };

    let flush_compact =
        |elements: &mut Vec<Value>,
         compact_buffer: &mut Vec<(String, String)>,
         full_buffer: &mut Vec<String>| {
            if compact_buffer.is_empty() {
                return;
            }
            let mut index = 0usize;
            while index + 1 < compact_buffer.len() {
                let (ref left_label, ref left_value) = compact_buffer[index];
                let (ref right_label, ref right_value) = compact_buffer[index + 1];
                elements.push(json!({
                    "tag": "column_set",
                    "flex_mode": "bisect",
                    "horizontal_spacing": "8px",
                    "columns": [
                        {
                            "tag": "column",
                            "width": "weighted",
                            "weight": 1,
                            "vertical_align": "top",
                            "elements": [{
                                "tag": "markdown",
                                "content": format_field_markdown(left_label, left_value)
                            }]
                        },
                        {
                            "tag": "column",
                            "width": "weighted",
                            "weight": 1,
                            "vertical_align": "top",
                            "elements": [{
                                "tag": "markdown",
                                "content": format_field_markdown(right_label, right_value)
                            }]
                        }
                    ]
                }));
                index += 2;
            }
            if index < compact_buffer.len() {
                let (ref label, ref value) = compact_buffer[index];
                full_buffer.push(format_field_markdown(label, value));
            }
            compact_buffer.clear();
        };

    for field in fields {
        let Some(object) = field.as_object() else {
            continue;
        };
        let label = object
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let value = object
            .get("value")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if label.is_empty() && value.is_empty() {
            continue;
        }
        if is_compact_field(label, value) {
            flush_full(&mut elements, &mut full_buffer);
            compact_buffer.push((label.to_string(), value.to_string()));
        } else {
            flush_compact(&mut elements, &mut compact_buffer, &mut full_buffer);
            full_buffer.push(format_field_markdown(label, value));
        }
    }
    flush_compact(&mut elements, &mut compact_buffer, &mut full_buffer);
    flush_full(&mut elements, &mut full_buffer);
    elements
}

fn build_single_qrcode_hero_element(link: &Value) -> Value {
    let subtitle = link
        .get("subtitle")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let caption = link
        .get("qrcode_caption")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("扫码安装");
    let label = link
        .get("label")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("下载安装包 →");
    let url = link.get("url").and_then(Value::as_str).unwrap_or("");
    let img_key = link.get("img_key").and_then(Value::as_str).unwrap_or("");
    let alt_label = link
        .get("label")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("扫码下载");
    let left_text = if subtitle.is_empty() {
        format!("<font color='grey'>{caption}</font>")
    } else {
        format!("**{subtitle}**  <font color='grey'>{caption}</font>")
    };
    json!({
        "tag": "column_set",
        "flex_mode": "none",
        "horizontal_spacing": "10px",
        "horizontal_align": "left",
        "columns": [
            {
                "tag": "column",
                "width": "weighted",
                "weight": 1,
                "background_style": "blue-50",
                "padding": "8px 10px 8px 10px",
                "vertical_align": "center",
                "vertical_spacing": "4px",
                "elements": [
                    {
                        "tag": "markdown",
                        "text_size": "notation",
                        "content": left_text
                    },
                    {
                        "tag": "button",
                        "text": { "tag": "plain_text", "content": label },
                        "type": "primary_filled",
                        "size": "small",
                        "width": "fill",
                        "behaviors": [{ "type": "open_url", "default_url": url }]
                    }
                ]
            },
            {
                "tag": "column",
                "width": "80px",
                "vertical_align": "center",
                "elements": [
                    {
                        "tag": "img",
                        "img_key": img_key,
                        "alt": { "tag": "plain_text", "content": alt_label },
                        "scale_type": "crop_center",
                        "size": "76px 76px",
                        "corner_radius": "6px",
                        "preview": true
                    }
                ]
            }
        ]
    })
}

fn build_multi_qrcode_grid_elements(qr_links: &[Value]) -> Vec<Value> {
    let mut rows = Vec::new();
    for chunk in qr_links.chunks(3) {
        let mut columns = Vec::new();
        for item in chunk {
            let label = item
                .get("label")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or("扫码下载");
            let url = item.get("url").and_then(Value::as_str).unwrap_or("");
            let img_key = item.get("img_key").and_then(Value::as_str).unwrap_or("");
            let mut column_elements = vec![
                json!({
                    "tag": "img",
                    "img_key": img_key,
                    "alt": { "tag": "plain_text", "content": label },
                    "scale_type": "crop_center",
                    "size": "68px 68px",
                    "corner_radius": "6px",
                    "preview": true
                }),
                json!({
                    "tag": "markdown",
                    "text_align": "center",
                    "text_size": "notation",
                    "content": format!("[{label}]({url})")
                }),
            ];
            let subtitle = item
                .get("subtitle")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if !subtitle.is_empty() {
                column_elements.push(json!({
                    "tag": "markdown",
                    "text_align": "center",
                    "text_size": "notation",
                    "content": format!("<font color='grey'>{subtitle}</font>")
                }));
            }
            columns.push(json!({
                "tag": "column",
                "width": "weighted",
                "weight": 1,
                "background_style": "grey-100",
                "padding": "6px 6px 6px 6px",
                "vertical_align": "top",
                "vertical_spacing": "2px",
                "elements": column_elements
            }));
        }
        let flex_mode = match chunk.len() {
            3 => "trisect",
            2 => "bisect",
            _ => "none",
        };
        rows.push(json!({
            "tag": "column_set",
            "flex_mode": flex_mode,
            "horizontal_spacing": "6px",
            "columns": columns
        }));
    }
    rows
}

pub fn build_markdown_card(options: &MarkdownCardOptions) -> Value {
    let mut qr_links = Vec::new();
    let mut plain_links = Vec::new();
    for raw_link in &options.links {
        let Some(object) = raw_link.as_object() else {
            continue;
        };
        let url = object
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if url.is_empty() {
            continue;
        }
        let img_key = object
            .get("img_key")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let show_qrcode = object
            .get("show_qrcode")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut normalized = object.clone();
        normalized.insert("url".to_string(), Value::String(url.to_string()));
        if show_qrcode && !img_key.is_empty() && qr_links.len() < MAX_CARD_QRCODE_LINKS {
            normalized.insert("img_key".to_string(), Value::String(img_key.to_string()));
            qr_links.push(Value::Object(normalized));
        } else {
            plain_links.push(Value::Object(normalized));
        }
    }

    let clean_status_tag = options.status_tag.trim();
    let mut header_text_tags = Vec::new();
    let mut overflow_tags: Vec<(String, String)> = Vec::new();
    let mut seen_header_tags = HashSet::new();
    if !clean_status_tag.is_empty() {
        seen_header_tags.insert(clean_status_tag.to_string());
    }
    let max_custom_header_tags = MAX_HEADER_TEXT_TAGS - usize::from(!clean_status_tag.is_empty());

    if let Some(ref tags) = options.tags {
        for raw_tag in tags {
            let Some(object) = raw_tag.as_object() else {
                continue;
            };
            let tag_text = object
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if tag_text.is_empty() || seen_header_tags.contains(tag_text) {
                continue;
            }
            let tag_color = normalize_feishu_text_tag_color(
                object.get("color").and_then(Value::as_str).unwrap_or("blue"),
            );
            if header_text_tags.len() < max_custom_header_tags {
                seen_header_tags.insert(tag_text.to_string());
                header_text_tags.push(json!({
                    "tag": "text_tag",
                    "text": { "tag": "plain_text", "content": tag_text },
                    "color": tag_color
                }));
            } else {
                overflow_tags.push((tag_text.to_string(), tag_color));
            }
        }
    }

    let template = if options.template.trim().is_empty() {
        "blue"
    } else {
        options.template.trim()
    };

    if !clean_status_tag.is_empty() {
        let status_color = if options.status_tag_color.trim().is_empty() {
            template
        } else {
            options.status_tag_color.trim()
        };
        header_text_tags.push(json!({
            "tag": "text_tag",
            "text": { "tag": "plain_text", "content": clean_status_tag },
            "color": normalize_feishu_text_tag_color(status_color)
        }));
    }

    let mut elements = Vec::new();
    if qr_links.len() == 1 {
        elements.push(build_single_qrcode_hero_element(&qr_links[0]));
    }
    if !overflow_tags.is_empty() {
        let rendered = overflow_tags
            .iter()
            .map(|(text, color)| format!("<text_tag color='{color}'>{text}</text_tag>"))
            .collect::<Vec<String>>()
            .join(" ");
        elements.push(json!({
            "tag": "markdown",
            "text_size": "notation",
            "content": rendered
        }));
    }

    let structured_fields = options.fields.as_deref().unwrap_or(&[]);
    if !structured_fields.is_empty() || options.tags.is_some() {
        if !structured_fields.is_empty() {
            elements.extend(build_compact_fields_elements(structured_fields));
        }
        let clean_extra = options.extra_content.trim();
        if !clean_extra.is_empty() {
            elements.push(json!({
                "tag": "markdown",
                "content": normalize_markdown_tag_colors(clean_extra)
            }));
        }
    } else if !options.content.is_empty() {
        elements.push(json!({
            "tag": "markdown",
            "content": normalize_markdown_tag_colors(&options.content)
        }));
    }

    if qr_links.len() >= 2 {
        elements.extend(build_multi_qrcode_grid_elements(&qr_links));
    }
    if !plain_links.is_empty() {
        let link_tokens: Vec<String> = plain_links
            .iter()
            .map(|item| {
                let label = item
                    .get("label")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .unwrap_or("打开链接");
                let url = item.get("url").and_then(Value::as_str).unwrap_or("");
                format!("[{label}]({url})")
            })
            .collect();
        elements.push(json!({
            "tag": "markdown",
            "text_size": "notation",
            "content": link_tokens.join(" · ")
        }));
    }

    if !options.buttons.is_empty() {
        for button in &options.buttons {
            let Some(object) = button.as_object() else {
                continue;
            };
            let text = object
                .get("text")
                .or_else(|| object.get("label"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or("打开链接");
            let url = object
                .get("url")
                .or_else(|| object.get("default_url"))
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if url.is_empty() {
                continue;
            }
            let button_type = object
                .get("type")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or("default");
            elements.push(json!({
                "tag": "button",
                "text": { "tag": "plain_text", "content": text },
                "type": button_type,
                "size": "small",
                "behaviors": [{ "type": "open_url", "default_url": url }]
            }));
        }
    }

    if !options.image_key.trim().is_empty() {
        let mut image_element = Map::new();
        image_element.insert("tag".to_string(), json!("img"));
        image_element.insert("img_key".to_string(), json!(options.image_key.trim()));
        let alt_text = if options.alt_text.trim().is_empty() {
            "图片"
        } else {
            options.alt_text.trim()
        };
        image_element.insert(
            "alt".to_string(),
            json!({ "tag": "plain_text", "content": alt_text }),
        );
        if let Some(width) = options.custom_width {
            image_element.insert("custom_width".to_string(), json!(width.clamp(278, 580)));
        }
        elements.push(Value::Object(image_element));
    }

    let clean_error_summary = options.error_summary.trim();
    if !clean_error_summary.is_empty() {
        elements.push(json!({
            "tag": "collapsible_panel",
            "expanded": false,
            "padding": "6px 10px 6px 10px",
            "header": {
                "title": { "tag": "plain_text", "content": "查看报错摘要" }
            },
            "border": { "color": "red", "corner_radius": "6px" },
            "elements": [{
                "tag": "markdown",
                "content": format!("```\n{clean_error_summary}\n```")
            }]
        }));
    }

    let clean_footer_left = options.footer_left.trim();
    let clean_footer_right = options.footer_right.trim();
    let detail_url = options.detail_url.trim();
    let show_detail = options.include_detail_button && !detail_url.is_empty();
    let detail_button_text = if options.detail_button_text.trim().is_empty() {
        "查看详情"
    } else {
        options.detail_button_text.trim()
    };

    if show_detail || !clean_footer_left.is_empty() || !clean_footer_right.is_empty() {
        elements.push(json!({ "tag": "hr" }));
        let mut footer_columns = Vec::new();
        if show_detail {
            let meta_parts: Vec<&str> = [clean_footer_left, clean_footer_right]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect();
            if !meta_parts.is_empty() {
                footer_columns.push(json!({
                    "tag": "column",
                    "width": "weighted",
                    "weight": 1,
                    "vertical_align": "center",
                    "elements": [{
                        "tag": "markdown",
                        "text_size": "notation",
                        "content": format!("<font color='grey'>{}</font>", meta_parts.join(" · "))
                    }]
                }));
            }
            footer_columns.push(json!({
                "tag": "column",
                "width": "auto",
                "vertical_align": "center",
                "elements": [{
                    "tag": "button",
                    "text": { "tag": "plain_text", "content": detail_button_text },
                    "type": "default",
                    "size": "small",
                    "behaviors": [{ "type": "open_url", "default_url": detail_url }]
                }]
            }));
        } else {
            if !clean_footer_left.is_empty() {
                footer_columns.push(json!({
                    "tag": "column",
                    "width": "weighted",
                    "weight": 1,
                    "vertical_align": "center",
                    "elements": [{
                        "tag": "markdown",
                        "text_size": "notation",
                        "content": format!("<font color='grey'>{clean_footer_left}</font>")
                    }]
                }));
            }
            if !clean_footer_right.is_empty() {
                footer_columns.push(json!({
                    "tag": "column",
                    "width": "auto",
                    "vertical_align": "center",
                    "elements": [{
                        "tag": "markdown",
                        "text_align": "right",
                        "text_size": "notation",
                        "content": format!("<font color='grey'>{clean_footer_right}</font>")
                    }]
                }));
            }
        }
        elements.push(json!({
            "tag": "column_set",
            "flex_mode": "none",
            "horizontal_spacing": "8px",
            "columns": footer_columns
        }));
    }

    let mut header = Map::new();
    header.insert(
        "title".to_string(),
        json!({ "tag": "plain_text", "content": options.title }),
    );
    header.insert("template".to_string(), json!(template));
    header.insert("padding".to_string(), json!("8px 12px 8px 12px"));
    if !options.subtitle.trim().is_empty() {
        header.insert(
            "subtitle".to_string(),
            json!({ "tag": "plain_text", "content": options.subtitle.trim() }),
        );
    }
    let clean_icon = normalize_feishu_icon_token(&options.icon_token);
    if !clean_icon.is_empty() {
        header.insert(
            "icon".to_string(),
            json!({
                "tag": "standard_icon",
                "token": clean_icon,
                "color": normalize_feishu_text_tag_color(template)
            }),
        );
    }
    if !header_text_tags.is_empty() {
        header.insert("text_tag_list".to_string(), Value::Array(header_text_tags));
    }

    let mut card_config = Map::new();
    card_config.insert("update_multi".to_string(), json!(true));
    let width_mode = if options.width_mode.trim().is_empty() {
        "compact"
    } else {
        options.width_mode.trim()
    };
    card_config.insert("width_mode".to_string(), json!(width_mode));
    if !options.summary.trim().is_empty() {
        card_config.insert(
            "summary".to_string(),
            json!({ "content": options.summary.trim() }),
        );
    }

    json!({
        "schema": "2.0",
        "config": Value::Object(card_config),
        "header": Value::Object(header),
        "body": {
            "padding": "8px 12px 8px 12px",
            "vertical_spacing": "6px",
            "elements": elements
        }
    })
}

pub async fn send_interactive_card(
    state: &LarkPluginState,
    credentials: &FeishuCredentials,
    receive_id_type: &str,
    receive_id: &str,
    card: &Value,
    uuid_key: Option<&str>,
    access_token: Option<&str>,
) -> Result<Value, String> {
    let token = match access_token {
        Some(value) if !value.is_empty() => value.to_string(),
        _ => get_tenant_access_token(state, credentials, false).await?,
    };
    let content =
        serde_json::to_string(card).map_err(|error| format!("序列化飞书卡片失败：{error}"))?;
    let mut payload = json!({
        "receive_id": receive_id,
        "msg_type": "interactive",
        "content": content
    });
    if let Some(key) = uuid_key.map(str::trim).filter(|value| !value.is_empty()) {
        if let Some(object) = payload.as_object_mut() {
            object.insert("uuid".to_string(), json!(key));
        }
    }
    let response = state
        .http_client
        .post(format!("{}/im/v1/messages", credentials.endpoints.open_base_url))
        .query(&[("receive_id_type", receive_id_type)])
        .header("Authorization", format!("Bearer {token}"))
        .json(&payload)
        .send()
        .await
        .map_err(|error| format!("发送飞书消息失败：{error}"))?;
    let status = response.status();
    let data: Value = response.json().await.unwrap_or_else(|_| json!({}));
    if status != StatusCode::OK || data.get("code").and_then(Value::as_i64) != Some(0) {
        let message = data.get("msg").and_then(Value::as_str).unwrap_or("未知错误");
        return Err(format!(
            "发送飞书消息失败（{receive_id_type}={receive_id}）：{message}"
        ));
    }
    Ok(data.get("data").cloned().unwrap_or_else(|| json!({})))
}

pub async fn reply_interactive_card(
    state: &LarkPluginState,
    credentials: &FeishuCredentials,
    parent_message_id: &str,
    card: &Value,
    reply_in_thread: bool,
    uuid_key: Option<&str>,
    access_token: Option<&str>,
) -> Result<Value, String> {
    let token = match access_token {
        Some(value) if !value.is_empty() => value.to_string(),
        _ => get_tenant_access_token(state, credentials, false).await?,
    };
    let content =
        serde_json::to_string(card).map_err(|error| format!("序列化飞书卡片失败：{error}"))?;
    let mut payload = json!({
        "msg_type": "interactive",
        "content": content,
        "reply_in_thread": reply_in_thread
    });
    if let Some(key) = uuid_key.map(str::trim).filter(|value| !value.is_empty()) {
        if let Some(object) = payload.as_object_mut() {
            object.insert("uuid".to_string(), json!(key));
        }
    }
    let response = state
        .http_client
        .post(format!(
            "{}/im/v1/messages/{parent_message_id}/reply",
            credentials.endpoints.open_base_url
        ))
        .header("Authorization", format!("Bearer {token}"))
        .json(&payload)
        .send()
        .await
        .map_err(|error| format!("回复飞书消息失败：{error}"))?;
    let status = response.status();
    let data: Value = response.json().await.unwrap_or_else(|_| json!({}));
    if status != StatusCode::OK || data.get("code").and_then(Value::as_i64) != Some(0) {
        let message = data.get("msg").and_then(Value::as_str).unwrap_or("未知错误");
        return Err(format!(
            "回复飞书消息失败（message_id={parent_message_id}）：{message}"
        ));
    }
    Ok(data.get("data").cloned().unwrap_or_else(|| json!({})))
}

pub async fn update_card_message(
    state: &LarkPluginState,
    credentials: &FeishuCredentials,
    message_id: &str,
    card: &Value,
) -> Result<(), String> {
    let trimmed_id = message_id.trim();
    if trimmed_id.is_empty() {
        return Ok(());
    }
    let token = get_tenant_access_token(state, credentials, false).await?;
    let content =
        serde_json::to_string(card).map_err(|error| format!("序列化飞书卡片失败：{error}"))?;
    let response = state
        .http_client
        .patch(format!(
            "{}/im/v1/messages/{trimmed_id}",
            credentials.endpoints.open_base_url
        ))
        .header("Authorization", format!("Bearer {token}"))
        .json(&json!({
            "msg_type": "interactive",
            "content": content
        }))
        .send()
        .await
        .map_err(|error| format!("更新飞书卡片失败：{error}"))?;
    let status = response.status();
    let data: Value = response.json().await.unwrap_or_else(|_| json!({}));
    if status != StatusCode::OK || data.get("code").and_then(Value::as_i64) != Some(0) {
        let message = data.get("msg").and_then(Value::as_str).unwrap_or("未知错误");
        return Err(format!("更新飞书卡片失败（message_id={trimmed_id}）：{message}"));
    }
    Ok(())
}

pub async fn send_text_message(
    state: &LarkPluginState,
    credentials: &FeishuCredentials,
    receive_id_type: &str,
    receive_id: &str,
    text: &str,
) -> Result<Value, String> {
    let token = get_tenant_access_token(state, credentials, false).await?;
    let content = json!({ "text": text }).to_string();
    let response = state
        .http_client
        .post(format!("{}/im/v1/messages", credentials.endpoints.open_base_url))
        .query(&[("receive_id_type", receive_id_type)])
        .header("Authorization", format!("Bearer {token}"))
        .json(&json!({
            "receive_id": receive_id,
            "msg_type": "text",
            "content": content
        }))
        .send()
        .await
        .map_err(|error| format!("发送飞书文本消息失败：{error}"))?;
    let status = response.status();
    let data: Value = response.json().await.unwrap_or_else(|_| json!({}));
    if status != StatusCode::OK || data.get("code").and_then(Value::as_i64) != Some(0) {
        let message = data.get("msg").and_then(Value::as_str).unwrap_or("未知错误");
        return Err(format!("发送飞书文本消息失败：{message}"));
    }
    Ok(data.get("data").cloned().unwrap_or_else(|| json!({})))
}

pub async fn send_urgent_notification(
    state: &LarkPluginState,
    credentials: &FeishuCredentials,
    message_id: &str,
    open_ids: &[String],
    urgent_type: &str,
    access_token: Option<&str>,
) -> Result<Value, String> {
    let cleaned_ids: Vec<&str> = open_ids
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .collect();
    if message_id.trim().is_empty() || cleaned_ids.is_empty() {
        return Ok(json!({ "skipped": true }));
    }
    let endpoint_action = match urgent_type.trim().to_ascii_lowercase().as_str() {
        URGENT_MODE_APP => "urgent_app",
        URGENT_MODE_SMS => "urgent_sms",
        URGENT_MODE_PHONE => "urgent_phone",
        _ => return Ok(json!({ "skipped": true })),
    };
    let token = match access_token {
        Some(value) if !value.is_empty() => value.to_string(),
        _ => get_tenant_access_token(state, credentials, false).await?,
    };
    let response = state
        .http_client
        .patch(format!(
            "{}/im/v1/messages/{}/{endpoint_action}",
            credentials.endpoints.open_base_url,
            message_id.trim()
        ))
        .query(&[("user_id_type", "open_id")])
        .header("Authorization", format!("Bearer {token}"))
        .json(&json!({ "user_id_list": cleaned_ids }))
        .send()
        .await
        .map_err(|error| format!("发送飞书加急提醒失败：{error}"))?;
    let status = response.status();
    let data: Value = response.json().await.unwrap_or_else(|_| json!({}));
    if status != StatusCode::OK || data.get("code").and_then(Value::as_i64) != Some(0) {
        let message = data.get("msg").and_then(Value::as_str).unwrap_or("未知错误");
        return Err(format!(
            "发送飞书加急提醒失败（{endpoint_action}，需开通 im:message.urgent 权限）：{message}"
        ));
    }
    Ok(data.get("data").cloned().unwrap_or_else(|| json!({})))
}

pub async fn send_custom_webhook_card(
    state: &LarkPluginState,
    webhook_url: &str,
    card: &Value,
    webhook_secret: &str,
) -> Result<Value, String> {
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
    Ok(data)
}

pub fn generate_qrcode_png_bytes(
    data: &str,
    box_size: u32,
    border: u32,
) -> Result<Vec<u8>, String> {
    let trimmed = data.trim();
    if trimmed.is_empty() {
        return Err("二维码内容不能为空。".to_string());
    }
    if trimmed.len() > MAX_QRCODE_URL_LENGTH {
        return Err(format!(
            "二维码内容长度不能超过 {MAX_QRCODE_URL_LENGTH} 个字符。"
        ));
    }
    if box_size == 0 {
        return Err("二维码尺寸参数必须为合法正数。".to_string());
    }
    let code = QrCode::with_error_correction_level(trimmed.as_bytes(), EcLevel::M)
        .map_err(|error| format!("生成二维码矩阵失败：{error}"))?;
    let modules_width = code.width() as u32;
    let total_modules = modules_width + border * 2;
    let image_size = total_modules * box_size;
    let mut pixels = vec![255u8; (image_size * image_size) as usize];

    for module_y in 0..modules_width {
        for module_x in 0..modules_width {
            if code[(module_x as usize, module_y as usize)] == Color::Dark {
                let start_x = (module_x + border) * box_size;
                let start_y = (module_y + border) * box_size;
                for offset_y in 0..box_size {
                    let row_offset = ((start_y + offset_y) * image_size + start_x) as usize;
                    for offset_x in 0..box_size {
                        pixels[row_offset + offset_x as usize] = 0;
                    }
                }
            }
        }
    }

    let mut buffer = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut buffer, image_size, image_size);
        encoder.set_color(png::ColorType::Grayscale);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|error| format!("编码二维码 PNG 头部失败：{error}"))?;
        writer
            .write_image_data(&pixels)
            .map_err(|error| format!("写入二维码 PNG 数据失败：{error}"))?;
    }
    Ok(buffer)
}

pub async fn upload_feishu_image(
    state: &LarkPluginState,
    credentials: &FeishuCredentials,
    image_bytes: Vec<u8>,
    filename: &str,
    image_type: &str,
    access_token: Option<&str>,
) -> Result<String, String> {
    if image_bytes.is_empty() {
        return Err("上传的图片内容不能为空。".to_string());
    }
    let token = match access_token {
        Some(value) if !value.is_empty() => value.to_string(),
        _ => get_tenant_access_token(state, credentials, false).await?,
    };
    let clean_name = if filename.trim().is_empty() {
        "image.png"
    } else {
        filename.trim()
    };
    let clean_type = if image_type.trim().is_empty() {
        "message"
    } else {
        image_type.trim()
    };
    let part = reqwest::multipart::Part::bytes(image_bytes).file_name(clean_name.to_string());
    let form = reqwest::multipart::Form::new()
        .text("image_type", clean_type.to_string())
        .part("image", part);
    let response = state
        .http_client
        .post(format!("{}/im/v1/images", credentials.endpoints.open_base_url))
        .header("Authorization", format!("Bearer {token}"))
        .multipart(form)
        .send()
        .await
        .map_err(|error| format!("上传飞书图片失败：{error}"))?;
    let status = response.status();
    let data: Value = response.json().await.unwrap_or_else(|_| json!({}));
    if status != StatusCode::OK || data.get("code").and_then(Value::as_i64) != Some(0) {
        let message = data.get("msg").and_then(Value::as_str).unwrap_or("未知错误");
        return Err(format!("上传飞书图片失败（需开通 im:resource 权限）：{message}"));
    }
    let image_key = data
        .pointer("/data/image_key")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    if image_key.is_empty() {
        return Err("飞书未返回 image_key。".to_string());
    }
    Ok(image_key)
}

pub fn infer_feishu_file_type(filename: &str, requested_type: &str) -> &'static str {
    match requested_type.trim().to_ascii_lowercase().as_str() {
        "opus" => return "opus",
        "mp4" => return "mp4",
        "pdf" => return "pdf",
        "doc" => return "doc",
        "xls" => return "xls",
        "ppt" => return "ppt",
        "stream" => return "stream",
        _ => {}
    }
    let lowered = filename.trim().to_ascii_lowercase();
    if lowered.ends_with(".pdf") {
        "pdf"
    } else if lowered.ends_with(".doc") || lowered.ends_with(".docx") {
        "doc"
    } else if lowered.ends_with(".xls") || lowered.ends_with(".xlsx") {
        "xls"
    } else if lowered.ends_with(".ppt") || lowered.ends_with(".pptx") {
        "ppt"
    } else if lowered.ends_with(".mp4") {
        "mp4"
    } else if lowered.ends_with(".opus") {
        "opus"
    } else {
        "stream"
    }
}

pub async fn upload_feishu_file(
    state: &LarkPluginState,
    credentials: &FeishuCredentials,
    file_bytes: Vec<u8>,
    filename: &str,
    file_type: &str,
    access_token: Option<&str>,
) -> Result<String, String> {
    if file_bytes.is_empty() {
        return Err("上传的文件内容不能为空。".to_string());
    }
    if file_bytes.len() > MAX_FILE_UPLOAD_BYTES {
        return Err("飞书 IM 文件上传大小不能超过 30 MB。".to_string());
    }
    let token = match access_token {
        Some(value) if !value.is_empty() => value.to_string(),
        _ => get_tenant_access_token(state, credentials, false).await?,
    };
    let clean_name = if filename.trim().is_empty() {
        "attachment.bin"
    } else {
        filename.trim()
    };
    let resolved_type = infer_feishu_file_type(clean_name, file_type);
    let part = reqwest::multipart::Part::bytes(file_bytes).file_name(clean_name.to_string());
    let form = reqwest::multipart::Form::new()
        .text("file_type", resolved_type.to_string())
        .text("file_name", clean_name.to_string())
        .part("file", part);
    let response = state
        .http_client
        .post(format!("{}/im/v1/files", credentials.endpoints.open_base_url))
        .header("Authorization", format!("Bearer {token}"))
        .multipart(form)
        .send()
        .await
        .map_err(|error| format!("上传飞书文件失败：{error}"))?;
    let status = response.status();
    let data: Value = response.json().await.unwrap_or_else(|_| json!({}));
    if status != StatusCode::OK || data.get("code").and_then(Value::as_i64) != Some(0) {
        let message = data.get("msg").and_then(Value::as_str).unwrap_or("未知错误");
        return Err(format!("上传飞书文件失败（需开通 im:resource 权限）：{message}"));
    }
    let file_key = data
        .pointer("/data/file_key")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    if file_key.is_empty() {
        return Err("飞书未返回 file_key。".to_string());
    }
    Ok(file_key)
}

pub async fn send_file_message(
    state: &LarkPluginState,
    credentials: &FeishuCredentials,
    receive_id_type: &str,
    receive_id: &str,
    file_key: &str,
    access_token: Option<&str>,
) -> Result<Value, String> {
    let token = match access_token {
        Some(value) if !value.is_empty() => value.to_string(),
        _ => get_tenant_access_token(state, credentials, false).await?,
    };
    let response = state
        .http_client
        .post(format!("{}/im/v1/messages", credentials.endpoints.open_base_url))
        .query(&[("receive_id_type", receive_id_type)])
        .header("Authorization", format!("Bearer {token}"))
        .json(&json!({
            "receive_id": receive_id,
            "msg_type": "file",
            "content": json!({ "file_key": file_key }).to_string()
        }))
        .send()
        .await
        .map_err(|error| format!("发送飞书文件消息失败：{error}"))?;
    let status = response.status();
    let data: Value = response.json().await.unwrap_or_else(|_| json!({}));
    if status != StatusCode::OK || data.get("code").and_then(Value::as_i64) != Some(0) {
        let message = data.get("msg").and_then(Value::as_str).unwrap_or("未知错误");
        return Err(format!("发送飞书文件消息失败：{message}"));
    }
    Ok(data.get("data").cloned().unwrap_or_else(|| json!({})))
}

pub async fn send_image_message(
    state: &LarkPluginState,
    credentials: &FeishuCredentials,
    receive_id_type: &str,
    receive_id: &str,
    image_key: &str,
    access_token: Option<&str>,
) -> Result<Value, String> {
    let token = match access_token {
        Some(value) if !value.is_empty() => value.to_string(),
        _ => get_tenant_access_token(state, credentials, false).await?,
    };
    let response = state
        .http_client
        .post(format!("{}/im/v1/messages", credentials.endpoints.open_base_url))
        .query(&[("receive_id_type", receive_id_type)])
        .header("Authorization", format!("Bearer {token}"))
        .json(&json!({
            "receive_id": receive_id,
            "msg_type": "image",
            "content": json!({ "image_key": image_key }).to_string()
        }))
        .send()
        .await
        .map_err(|error| format!("发送飞书图片消息失败：{error}"))?;
    let status = response.status();
    let data: Value = response.json().await.unwrap_or_else(|_| json!({}));
    if status != StatusCode::OK || data.get("code").and_then(Value::as_i64) != Some(0) {
        let message = data.get("msg").and_then(Value::as_str).unwrap_or("未知错误");
        return Err(format!("发送飞书图片消息失败：{message}"));
    }
    Ok(data.get("data").cloned().unwrap_or_else(|| json!({})))
}

pub fn invalidate_chats_cache(state: &LarkPluginState, app_id: &str, domain: &str) {
    if app_id.trim().is_empty() {
        return;
    }
    let clean_app_id = app_id.trim();
    state.chats_cache.remove(&format!("{domain}:{clean_app_id}"));
    state.chats_cache.remove(&format!("feishu:{clean_app_id}"));
    state.chats_cache.remove(&format!("lark:{clean_app_id}"));
}

pub async fn resolve_open_ids_by_emails(
    state: &LarkPluginState,
    credentials: &FeishuCredentials,
    emails: &[String],
) -> HashMap<String, String> {
    if !credentials.auto_match_email || emails.is_empty() {
        return HashMap::new();
    }
    let normalized: Vec<String> = {
        let mut seen = HashSet::new();
        emails
            .iter()
            .map(|email| email.trim().to_ascii_lowercase())
            .filter(|email| !email.is_empty() && email.contains('@') && seen.insert(email.clone()))
            .collect()
    };
    if normalized.is_empty() {
        return HashMap::new();
    }
    let Ok(token) = get_tenant_access_token(state, credentials, false).await else {
        return HashMap::new();
    };
    let mut matched = HashMap::new();
    for chunk in normalized.chunks(50) {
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

pub async fn fetch_feishu_user_profile(
    state: &LarkPluginState,
    credentials: &FeishuCredentials,
    open_id: &str,
) -> Result<Value, String> {
    let normalized = open_id.trim();
    if normalized.is_empty() {
        return Err("缺少飞书用户 open_id。".to_string());
    }
    let token = get_tenant_access_token(state, credentials, false).await?;
    let response = state
        .http_client
        .get(format!(
            "{}/contact/v3/users/{normalized}",
            credentials.endpoints.open_base_url
        ))
        .query(&[("user_id_type", "open_id")])
        .header("Authorization", format!("Bearer {token}"))
        .send()
        .await
        .map_err(|error| format!("获取飞书用户信息失败：{error}"))?;
    let status = response.status();
    let data: Value = response.json().await.unwrap_or_else(|_| json!({}));
    if status != StatusCode::OK || data.get("code").and_then(Value::as_i64) != Some(0) {
        let message = data.get("msg").and_then(Value::as_str).unwrap_or("未知错误");
        return Err(format!("获取飞书用户信息失败：{message}"));
    }
    let user_data = data.pointer("/data/user").cloned().unwrap_or_else(|| json!({}));
    Ok(json!({
        "open_id": user_data.get("open_id").and_then(Value::as_str).map(str::trim).filter(|value| !value.is_empty()).unwrap_or(normalized),
        "union_id": user_data.get("union_id").and_then(Value::as_str).unwrap_or("").trim(),
        "name": user_data.get("name").and_then(Value::as_str).unwrap_or("").trim(),
        "avatar_url": extract_avatar_url_from_value(user_data.get("avatar"))
    }))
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
        let mut entry = Map::new();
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

pub async fn fetch_visible_users_payload(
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
    let base_url = &credentials.endpoints.open_base_url;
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

            let scope_data = match state
                .http_client
                .get(format!("{base_url}/contact/v3/scopes"))
                .header("Authorization", format!("Bearer {token}"))
                .send()
                .await
            {
                Ok(response) => response.json::<Value>().await.unwrap_or_else(|_| json!({})),
                Err(_) => json!({}),
            };
            let scope_body = scope_data.get("data").cloned().unwrap_or_else(|| json!({}));

            let mut department_seeds: Vec<(String, &'static str)> = Vec::new();
            let mut seen_seeds = HashSet::new();
            if let Ok(department_response) = state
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
                if let Ok(department_json) = department_response.json::<Value>().await {
                    if department_json.get("code").and_then(Value::as_i64) == Some(0) {
                        if let Some(items) =
                            department_json.pointer("/data/items").and_then(Value::as_array)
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
                                let department_id = item
                                    .get("open_department_id")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .trim();
                                let parent_id = item
                                    .get("open_parent_department_id")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .trim();
                                if !department_id.is_empty()
                                    && (parent_id.is_empty() || !all_ids.contains(parent_id))
                                    && seen_seeds.insert(format!("open_department_id:{department_id}"))
                                {
                                    department_seeds
                                        .push((department_id.to_string(), "open_department_id"));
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
                            if let Some(department_id) = value
                                .as_str()
                                .map(str::trim)
                                .filter(|text| !text.is_empty())
                            {
                                let id_type = if department_id.starts_with("od-")
                                    || key.contains("open_department")
                                {
                                    "open_department_id"
                                } else {
                                    "department_id"
                                };
                                if seen_seeds.insert(format!("{id_type}:{department_id}")) {
                                    department_seeds.push((department_id.to_string(), id_type));
                                }
                            }
                        }
                    }
                }
            }

            let mut merged = Vec::new();
            for (department_id, id_type) in department_seeds {
                if let Ok(scoped_users) = fetch_users_by_department(
                    state,
                    base_url,
                    &token,
                    &department_id,
                    Some(id_type),
                )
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
                            if let Some(open_id) = item
                                .as_str()
                                .map(str::trim)
                                .filter(|text| !text.is_empty())
                            {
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

pub async fn fetch_visible_chats_payload(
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
