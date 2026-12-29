use std::sync::OnceLock;

use axum::http::StatusCode;
use regex::Regex;
use serde_json::{Value, json};
use url::Url;

use crate::LarkPluginState;
use crate::config::resolve_effective_credentials;
use crate::feishu_api::get_tenant_access_token;
use crate::oauth::get_feishu_user_credentials;

fn docx_url_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| Regex::new(r"/docx/([A-Za-z0-9_-]+)").expect("docx 正则编译失败"))
}

fn wiki_url_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| Regex::new(r"/wiki/([A-Za-z0-9_-]+)").expect("wiki 正则编译失败"))
}

pub fn parse_doc_reference(raw_reference: &str) -> Result<(String, String), String> {
    let text = raw_reference.trim();
    if text.is_empty() {
        return Err("飞书文档链接或 Token 不能为空。".to_string());
    }
    if let Some(captures) = docx_url_regex().captures(text) {
        if let Some(matched) = captures.get(1) {
            return Ok(("docx".to_string(), matched.as_str().to_string()));
        }
    }
    if let Some(captures) = wiki_url_regex().captures(text) {
        if let Some(matched) = captures.get(1) {
            return Ok(("wiki".to_string(), matched.as_str().to_string()));
        }
    }
    if let Ok(parsed) = Url::parse(text) {
        if matches!(parsed.scheme(), "http" | "https") {
            let parts: Vec<&str> = parsed
                .path()
                .split('/')
                .filter(|segment| !segment.is_empty())
                .collect();
            if parts.len() >= 2 {
                return Ok((
                    parts[parts.len() - 2].to_string(),
                    parts[parts.len() - 1].to_string(),
                ));
            }
        }
    }
    Ok(("docx".to_string(), text.to_string()))
}

async fn resolve_docs_token_and_base_url(
    state: &LarkPluginState,
    project_id: Option<i64>,
    user_id: Option<i64>,
) -> Result<(String, String), String> {
    let credentials = resolve_effective_credentials(state, project_id).await;
    let base_url = credentials
        .endpoints
        .open_base_url
        .trim_end_matches('/')
        .to_string();
    if let Some(uid) = user_id {
        if let Ok(user_credentials) = get_feishu_user_credentials(state, uid, project_id).await {
            if !user_credentials.access_token.trim().is_empty() {
                return Ok((base_url, user_credentials.access_token));
            }
        }
    }
    let tenant_token = get_tenant_access_token(state, &credentials, false).await?;
    Ok((base_url, tenant_token))
}

async fn resolve_wiki_node(
    state: &LarkPluginState,
    base_url: &str,
    access_token: &str,
    wiki_token: &str,
) -> Result<(String, String, String), String> {
    let response = state
        .http_client
        .get(format!("{base_url}/wiki/v2/spaces/get_node"))
        .header("Authorization", format!("Bearer {access_token}"))
        .query(&[("token", wiki_token)])
        .send()
        .await
        .map_err(|error| format!("解析飞书知识库节点失败：{error}"))?;
    let status = response.status();
    let data: Value = response.json().await.unwrap_or_else(|_| json!({}));
    if status != StatusCode::OK || data.get("code").and_then(Value::as_i64) != Some(0) {
        let message = data.get("msg").and_then(Value::as_str).unwrap_or("未知错误");
        return Err(format!("解析飞书知识库节点失败：{message}"));
    }
    let node = data.pointer("/data/node").cloned().unwrap_or_else(|| json!({}));
    let obj_token = node
        .get("obj_token")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let obj_type = node
        .get("obj_type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("docx")
        .to_string();
    let title = node
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if obj_token.is_empty() {
        return Err("飞书知识库节点未返回文档 obj_token。".to_string());
    }
    Ok((obj_type, obj_token, title))
}

pub async fn list_wiki_spaces(
    state: &LarkPluginState,
    project_id: Option<i64>,
    user_id: Option<i64>,
) -> Result<Value, String> {
    let (base_url, access_token) =
        resolve_docs_token_and_base_url(state, project_id, user_id).await?;
    let mut spaces = Vec::new();
    let mut page_token: Option<String> = None;
    loop {
        let mut query = vec![("page_size", "50".to_string())];
        if let Some(ref next) = page_token {
            query.push(("page_token", next.clone()));
        }
        let response = state
            .http_client
            .get(format!("{base_url}/wiki/v2/spaces"))
            .header("Authorization", format!("Bearer {access_token}"))
            .query(&query)
            .send()
            .await
            .map_err(|error| format!("获取飞书知识空间列表失败：{error}"))?;
        let status = response.status();
        let data: Value = response.json().await.unwrap_or_else(|_| json!({}));
        if status != StatusCode::OK || data.get("code").and_then(Value::as_i64) != Some(0) {
            let message = data.get("msg").and_then(Value::as_str).unwrap_or("未知错误");
            return Err(format!("获取飞书知识空间列表失败：{message}"));
        }
        if let Some(items) = data.pointer("/data/items").and_then(Value::as_array) {
            for item in items {
                spaces.push(json!({
                    "space_id": item.get("space_id").and_then(Value::as_str).unwrap_or(""),
                    "name": item.get("name").and_then(Value::as_str).unwrap_or(""),
                    "description": item.get("description").and_then(Value::as_str).unwrap_or(""),
                    "space_type": item.get("space_type").and_then(Value::as_str).unwrap_or(""),
                    "visibility": item.get("visibility").and_then(Value::as_str).unwrap_or("")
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
    Ok(json!({ "spaces": spaces }))
}

pub async fn list_wiki_children(
    state: &LarkPluginState,
    project_id: Option<i64>,
    user_id: Option<i64>,
    space_id: &str,
    parent_node_token: &str,
) -> Result<Value, String> {
    let trimmed_space = space_id.trim();
    if trimmed_space.is_empty() {
        return Err("飞书知识空间 space_id 不能为空。".to_string());
    }
    let (base_url, access_token) =
        resolve_docs_token_and_base_url(state, project_id, user_id).await?;
    let mut query = vec![("page_size", "50".to_string())];
    if !parent_node_token.trim().is_empty() {
        query.push(("parent_node_token", parent_node_token.trim().to_string()));
    }
    let response = state
        .http_client
        .get(format!("{base_url}/wiki/v2/spaces/{trimmed_space}/nodes"))
        .header("Authorization", format!("Bearer {access_token}"))
        .query(&query)
        .send()
        .await
        .map_err(|error| format!("获取飞书知识库节点列表失败：{error}"))?;
    let status = response.status();
    let data: Value = response.json().await.unwrap_or_else(|_| json!({}));
    if status != StatusCode::OK || data.get("code").and_then(Value::as_i64) != Some(0) {
        let message = data.get("msg").and_then(Value::as_str).unwrap_or("未知错误");
        return Err(format!("获取飞书知识库节点列表失败：{message}"));
    }
    let items = data
        .pointer("/data/items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let nodes: Vec<Value> = items
        .into_iter()
        .filter(|item| item.is_object())
        .map(|item| {
            json!({
                "node_token": item.get("node_token").and_then(Value::as_str).unwrap_or(""),
                "obj_token": item.get("obj_token").and_then(Value::as_str).unwrap_or(""),
                "obj_type": item.get("obj_type").and_then(Value::as_str).unwrap_or(""),
                "title": item.get("title").and_then(Value::as_str).filter(|value| !value.is_empty()).unwrap_or("未命名节点"),
                "has_child": item.get("has_child").and_then(Value::as_bool).unwrap_or(false)
            })
        })
        .collect();
    Ok(Value::Array(nodes))
}

pub async fn fetch_document_content(
    state: &LarkPluginState,
    project_id: Option<i64>,
    user_id: Option<i64>,
    document_url_or_token: &str,
) -> Result<Value, String> {
    let (base_url, access_token) =
        resolve_docs_token_and_base_url(state, project_id, user_id).await?;
    let (reference_type, reference_token) = parse_doc_reference(document_url_or_token)?;

    let mut title = String::new();
    let mut obj_type = reference_type.clone();
    let mut obj_token = reference_token.clone();
    if reference_type == "wiki" {
        let resolved = resolve_wiki_node(state, &base_url, &access_token, &reference_token).await?;
        obj_type = resolved.0;
        obj_token = resolved.1;
        title = resolved.2;
    }

    if obj_type != "docx" && obj_type != "doc" {
        return Err(format!(
            "暂不支持同步飞书 {obj_type} 类型节点，仅支持云文档（docx）。"
        ));
    }

    if title.is_empty() {
        if let Ok(meta_response) = state
            .http_client
            .get(format!("{base_url}/docx/v1/documents/{obj_token}"))
            .header("Authorization", format!("Bearer {access_token}"))
            .send()
            .await
        {
            if meta_response.status() == StatusCode::OK {
                if let Ok(meta_data) = meta_response.json::<Value>().await {
                    if meta_data.get("code").and_then(Value::as_i64) == Some(0) {
                        title = meta_data
                            .pointer("/data/document/title")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim()
                            .to_string();
                    }
                }
            }
        }
    }

    let content_response = state
        .http_client
        .get(format!("{base_url}/docx/v1/documents/{obj_token}/raw_content"))
        .header("Authorization", format!("Bearer {access_token}"))
        .send()
        .await
        .map_err(|error| format!("读取飞书文档内容失败：{error}"))?;
    let status = content_response.status();
    let content_data: Value = content_response.json().await.unwrap_or_else(|_| json!({}));
    if status != StatusCode::OK || content_data.get("code").and_then(Value::as_i64) != Some(0) {
        let message = content_data
            .get("msg")
            .and_then(Value::as_str)
            .unwrap_or("未知错误");
        return Err(format!("读取飞书文档内容失败：{message}"));
    }
    let content = content_data
        .pointer("/data/content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();

    Ok(json!({
        "token": obj_token,
        "obj_type": obj_type,
        "title": if title.is_empty() { obj_token.clone() } else { title },
        "content": content,
        "url": document_url_or_token
    }))
}

pub async fn get_document_raw_content(
    state: &LarkPluginState,
    project_id: Option<i64>,
    user_id: Option<i64>,
    document_id_or_url: &str,
) -> Result<Value, String> {
    let (base_url, access_token) =
        resolve_docs_token_and_base_url(state, project_id, user_id).await?;
    let (reference_type, reference_token) = parse_doc_reference(document_id_or_url)?;
    let document_id = if reference_type == "wiki" {
        resolve_wiki_node(state, &base_url, &access_token, &reference_token)
            .await?
            .1
    } else {
        reference_token
    };
    let response = state
        .http_client
        .get(format!("{base_url}/docx/v1/documents/{document_id}/raw_content"))
        .header("Authorization", format!("Bearer {access_token}"))
        .send()
        .await
        .map_err(|error| format!("读取飞书文档纯文本失败：{error}"))?;
    let status = response.status();
    let data: Value = response.json().await.unwrap_or_else(|_| json!({}));
    if status != StatusCode::OK || data.get("code").and_then(Value::as_i64) != Some(0) {
        let message = data.get("msg").and_then(Value::as_str).unwrap_or("未知错误");
        return Err(format!("读取飞书文档纯文本失败：{message}"));
    }
    let content = data
        .pointer("/data/content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    Ok(json!({
        "document_id": document_id,
        "content": content
    }))
}

pub async fn get_document_blocks(
    state: &LarkPluginState,
    project_id: Option<i64>,
    user_id: Option<i64>,
    document_id_or_url: &str,
) -> Result<Value, String> {
    let (base_url, access_token) =
        resolve_docs_token_and_base_url(state, project_id, user_id).await?;
    let (reference_type, reference_token) = parse_doc_reference(document_id_or_url)?;
    let document_id = if reference_type == "wiki" {
        resolve_wiki_node(state, &base_url, &access_token, &reference_token)
            .await?
            .1
    } else {
        reference_token
    };
    let mut blocks = Vec::new();
    let mut page_token: Option<String> = None;
    loop {
        let mut query = vec![("page_size", "500".to_string())];
        if let Some(ref next) = page_token {
            query.push(("page_token", next.clone()));
        }
        let response = state
            .http_client
            .get(format!("{base_url}/docx/v1/documents/{document_id}/blocks"))
            .header("Authorization", format!("Bearer {access_token}"))
            .query(&query)
            .send()
            .await
            .map_err(|error| format!("读取飞书文档块结构失败：{error}"))?;
        let status = response.status();
        let data: Value = response.json().await.unwrap_or_else(|_| json!({}));
        if status != StatusCode::OK || data.get("code").and_then(Value::as_i64) != Some(0) {
            let message = data.get("msg").and_then(Value::as_str).unwrap_or("未知错误");
            return Err(format!("读取飞书文档块结构失败：{message}"));
        }
        if let Some(items) = data.pointer("/data/items").and_then(Value::as_array) {
            blocks.extend(items.iter().cloned());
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
    Ok(json!({
        "document_id": document_id,
        "blocks": blocks
    }))
}
