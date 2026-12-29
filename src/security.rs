use aes::Aes256;
use aes::cipher::{BlockDecryptMut, KeyIvInit, block_padding::Pkcs7};
use axum::http::{HeaderMap, StatusCode};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use chrono::Utc;
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};

use crate::LarkPluginState;
use crate::config::{
    FeishuCredentials, list_all_configured_apps, load_gateway_service,
    resolve_effective_credentials,
};

pub const MAX_SIGNATURE_SKEW_SECONDS: i64 = 300;

type Aes256CbcDecryptor = cbc::Decryptor<Aes256>;

#[derive(Debug, Clone)]
pub struct CallerContext {
    pub user_id: i64,
    pub username: String,
    pub role: String,
}

pub fn constant_time_equal(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0u8;
    for (&left_byte, &right_byte) in left.iter().zip(right.iter()) {
        difference |= left_byte ^ right_byte;
    }
    difference == 0
}

fn hex_digit_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

pub fn percent_decode_header_value(raw_value: &str) -> String {
    let bytes = raw_value.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) = (
                hex_digit_value(bytes[index + 1]),
                hex_digit_value(bytes[index + 2]),
            ) {
                output.push((high << 4) | low);
                index += 3;
                continue;
            }
        }
        output.push(bytes[index]);
        index += 1;
    }
    String::from_utf8(output).unwrap_or_else(|_| raw_value.to_string())
}

pub fn caller_user_id_optional(headers: &HeaderMap) -> Option<i64> {
    headers
        .get("x-tasknexus-user-id")
        .and_then(|value| value.to_str().ok())
        .and_then(|text| text.trim().parse::<i64>().ok())
        .filter(|identifier| *identifier > 0)
}

pub fn require_authenticated_caller(
    headers: &HeaderMap,
) -> Result<CallerContext, (StatusCode, String)> {
    let user_id = caller_user_id_optional(headers)
        .ok_or_else(|| (StatusCode::UNAUTHORIZED, "请先登录。".to_string()))?;
    let raw_username = headers
        .get("x-tasknexus-username")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .trim();
    let username = percent_decode_header_value(raw_username);
    let raw_role = headers
        .get("x-tasknexus-role")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .trim();
    let role = percent_decode_header_value(raw_role)
        .trim()
        .to_ascii_uppercase();
    Ok(CallerContext {
        user_id,
        username,
        role,
    })
}

fn project_role_rank(role: &str) -> u8 {
    match role.trim().to_ascii_uppercase().as_str() {
        "OWNER" | "SUPER_ADMIN" | "SUPERADMIN" => 4,
        "MAINTAINER" | "ADMIN" => 3,
        "DEVELOPER" => 2,
        "REPORTER" => 1,
        _ => 0,
    }
}

pub async fn is_owner_user(pool: &PgPool, user_id: i64, role_header: &str) -> bool {
    if matches!(
        role_header.trim().to_ascii_uppercase().as_str(),
        "OWNER" | "SUPER_ADMIN" | "SUPERADMIN"
    ) {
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

pub async fn is_platform_admin_user(
    pool: Option<&PgPool>,
    caller: &CallerContext,
) -> bool {
    if matches!(
        caller.role.as_str(),
        "OWNER" | "SUPER_ADMIN" | "SUPERADMIN" | "MAINTAINER" | "ADMIN"
    ) {
        return true;
    }
    let Some(database) = pool else {
        return false;
    };
    sqlx::query_scalar::<_, bool>(
        "SELECT (platform_role IN ('OWNER', 'MAINTAINER') OR is_superuser) FROM public.users_user WHERE id = $1 LIMIT 1",
    )
    .bind(caller.user_id)
    .fetch_optional(database)
    .await
    .ok()
    .flatten()
    .unwrap_or(false)
}

pub async fn require_platform_config_edit(
    pool: Option<&PgPool>,
    caller: &CallerContext,
) -> Result<(), (StatusCode, String)> {
    if is_platform_admin_user(pool, caller).await {
        return Ok(());
    }
    Err((
        StatusCode::FORBIDDEN,
        "仅平台管理员可执行该操作。".to_string(),
    ))
}

pub async fn verify_project_role(
    pool: Option<&PgPool>,
    caller: &CallerContext,
    project_id: i64,
    minimum_role: &str,
) -> Result<(i64, String), (StatusCode, String)> {
    let required_rank = project_role_rank(minimum_role);
    let Some(database) = pool else {
        if project_role_rank(&caller.role) >= required_rank {
            return Ok((project_id, String::new()));
        }
        return Err((StatusCode::FORBIDDEN, "你无权操作该项目。".to_string()));
    };

    let project_name: Option<String> = sqlx::query_scalar(
        "SELECT name FROM public.projects_project WHERE id = $1 LIMIT 1",
    )
    .bind(project_id)
    .fetch_optional(database)
    .await
    .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, format!("查询项目失败：{error}")))?;
    let Some(name) = project_name else {
        return Err((StatusCode::FORBIDDEN, "目标项目不存在。".to_string()));
    };
    if is_owner_user(database, caller.user_id, &caller.role).await {
        return Ok((project_id, name));
    }
    let member_role: Option<String> = sqlx::query_scalar(
        "SELECT role FROM public.projects_projectmember WHERE project_id = $1 AND user_id = $2 LIMIT 1",
    )
    .bind(project_id)
    .bind(caller.user_id)
    .fetch_optional(database)
    .await
    .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, format!("查询项目成员失败：{error}")))?;
    let Some(role) = member_role else {
        return Err((StatusCode::FORBIDDEN, "你无权访问该项目。".to_string()));
    };
    if project_role_rank(&role) < required_rank {
        return Err((StatusCode::FORBIDDEN, "你无权编辑或管理该项目配置。".to_string()));
    }
    Ok((project_id, name))
}

pub async fn verify_user_project_permission_by_id(
    pool: &PgPool,
    user_id: i64,
    project_id: i64,
    permission_key: &str,
    task_creator_id: Option<i64>,
) -> bool {
    let user_row = sqlx::query(
        "SELECT platform_role, is_superuser FROM public.users_user WHERE id = $1 LIMIT 1",
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    let Some(row) = user_row else {
        return false;
    };
    let platform_role: String = row.try_get("platform_role").unwrap_or_default();
    let is_superuser: bool = row.try_get("is_superuser").unwrap_or(false);
    if is_superuser || platform_role.eq_ignore_ascii_case("OWNER") {
        return true;
    }

    let member_role: Option<String> = sqlx::query_scalar(
        "SELECT role FROM public.projects_projectmember WHERE project_id = $1 AND user_id = $2 LIMIT 1",
    )
    .bind(project_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    let Some(role) = member_role else {
        return false;
    };
    let rank = project_role_rank(&role);
    match permission_key {
        "project.view" => rank >= project_role_rank("REPORTER"),
        "project.edit" => rank >= project_role_rank("MAINTAINER"),
        "task.create" => rank >= project_role_rank("REPORTER"),
        "task.operate" => {
            rank >= project_role_rank("DEVELOPER")
                || task_creator_id.is_some_and(|creator_id| creator_id == user_id)
        }
        _ => rank >= project_role_rank("MAINTAINER"),
    }
}

fn extract_bearer_token(headers: &HeaderMap) -> Option<&str> {
    let raw = headers.get("authorization")?.to_str().ok()?.trim();
    raw.strip_prefix("Bearer ")
        .or_else(|| raw.strip_prefix("bearer "))
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

pub async fn verify_gateway_internal_auth(state: &LarkPluginState, headers: &HeaderMap) -> bool {
    let gateway_service = load_gateway_service(state).await;
    let mut expected_tokens: Vec<String> = Vec::new();
    for candidate in [
        gateway_service.token.trim(),
        state.gateway_token.trim(),
        state.internal_token.trim(),
    ] {
        if !candidate.is_empty() && !expected_tokens.iter().any(|existing| existing == candidate) {
            expected_tokens.push(candidate.to_string());
        }
    }
    if expected_tokens.is_empty() {
        return false;
    }

    if let Some(bearer) = extract_bearer_token(headers) {
        if expected_tokens
            .iter()
            .any(|expected| constant_time_equal(bearer.as_bytes(), expected.as_bytes()))
        {
            return true;
        }
    }

    if let Some(plugin_token) = headers
        .get("x-tasknexus-plugin-token")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        if expected_tokens
            .iter()
            .any(|expected| constant_time_equal(plugin_token.as_bytes(), expected.as_bytes()))
        {
            return true;
        }
    }

    false
}

pub fn decrypt_feishu_payload(
    encrypt_text: &str,
    encrypt_key: &str,
) -> Result<Value, (StatusCode, String)> {
    let trimmed_key = encrypt_key.trim();
    if trimmed_key.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "未配置飞书 Encrypt Key，无法解密加密回调请求。".to_string(),
        ));
    }
    let raw_cipher = BASE64_STANDARD
        .decode(encrypt_text.trim())
        .map_err(|_| {
            (
                StatusCode::FORBIDDEN,
                "飞书回调载荷解密失败，请核对 Encrypt Key 配置。".to_string(),
            )
        })?;
    if raw_cipher.len() <= 16 {
        return Err((
            StatusCode::FORBIDDEN,
            "飞书回调载荷解密失败，请核对 Encrypt Key 配置。".to_string(),
        ));
    }
    let key_digest = Sha256::digest(trimmed_key.as_bytes());
    let initialization_vector: [u8; 16] = raw_cipher[..16].try_into().map_err(|_| {
        (
            StatusCode::FORBIDDEN,
            "飞书回调载荷解密失败，请核对 Encrypt Key 配置。".to_string(),
        )
    })?;
    let ciphertext = &raw_cipher[16..];
    let plaintext = Aes256CbcDecryptor::new(&key_digest.into(), &initialization_vector.into())
        .decrypt_padded_vec_mut::<Pkcs7>(ciphertext)
        .map_err(|_| {
            (
                StatusCode::FORBIDDEN,
                "飞书回调载荷解密失败，请核对 Encrypt Key 配置。".to_string(),
            )
        })?;
    let parsed: Value = serde_json::from_slice(&plaintext).map_err(|_| {
        (
            StatusCode::FORBIDDEN,
            "飞书回调载荷解密失败，请核对 Encrypt Key 配置。".to_string(),
        )
    })?;
    if !parsed.is_object() {
        return Err((
            StatusCode::BAD_REQUEST,
            "解密后的飞书回调载荷不是合法 JSON 对象。".to_string(),
        ));
    }
    Ok(parsed)
}

pub fn verify_feishu_signature(
    timestamp: &str,
    nonce: &str,
    encrypt_key: &str,
    raw_body: &[u8],
    signature: &str,
    max_skew_seconds: i64,
) -> bool {
    let trimmed_key = encrypt_key.trim();
    if trimmed_key.is_empty() {
        return true;
    }
    let trimmed_timestamp = timestamp.trim();
    let trimmed_nonce = nonce.trim();
    let trimmed_signature = signature.trim();
    if trimmed_timestamp.is_empty() || trimmed_nonce.is_empty() || trimmed_signature.is_empty() {
        return false;
    }
    let Ok(request_time) = trimmed_timestamp.parse::<i64>() else {
        return false;
    };
    if max_skew_seconds > 0 && (Utc::now().timestamp() - request_time).abs() > max_skew_seconds {
        return false;
    }
    let mut hasher = Sha256::new();
    hasher.update(trimmed_timestamp.as_bytes());
    hasher.update(trimmed_nonce.as_bytes());
    hasher.update(trimmed_key.as_bytes());
    hasher.update(raw_body);
    let expected = hex::encode(hasher.finalize());
    constant_time_equal(expected.as_bytes(), trimmed_signature.as_bytes())
}

pub fn extract_verification_token(payload: &Value) -> String {
    if let Some(token) = payload
        .pointer("/header/token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return token.to_string();
    }
    payload
        .get("token")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string()
}

pub fn extract_header_app_id(payload: &Value) -> String {
    if let Some(app_id) = payload
        .pointer("/header/app_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return app_id.to_string();
    }
    payload
        .get("app_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string()
}

async fn select_candidate_configs(
    state: &LarkPluginState,
    project_id: Option<i64>,
) -> Vec<FeishuCredentials> {
    if project_id.is_some() {
        return vec![resolve_effective_credentials(state, project_id).await];
    }
    let candidates = list_all_configured_apps(state).await;
    if !candidates.is_empty() {
        return candidates;
    }
    vec![resolve_effective_credentials(state, None).await]
}

pub async fn parse_and_verify_http_callback(
    state: &LarkPluginState,
    headers: &HeaderMap,
    raw_body: &[u8],
    project_id: Option<i64>,
) -> Result<(Value, FeishuCredentials), (StatusCode, String)> {
    let outer_payload: Value = serde_json::from_slice(raw_body)
        .map_err(|_| (StatusCode::BAD_REQUEST, "请求体必须是合法 JSON。".to_string()))?;
    if !outer_payload.is_object() {
        return Err((
            StatusCode::BAD_REQUEST,
            "请求体必须是 JSON 对象。".to_string(),
        ));
    }

    let candidates = select_candidate_configs(state, project_id).await;
    let timestamp = headers
        .get("x-lark-request-timestamp")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .trim();
    let nonce = headers
        .get("x-lark-request-nonce")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .trim();
    let signature = headers
        .get("x-lark-signature")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .trim();

    let mut matched_credentials = candidates[0].clone();
    let payload = if let Some(encrypt_value) = outer_payload.get("encrypt") {
        let encrypt_text = encrypt_value.as_str().unwrap_or("").trim();
        let mut decrypted = None;
        for candidate in &candidates {
            if candidate.encrypt_key.trim().is_empty() {
                continue;
            }
            if let Ok(plain) = decrypt_feishu_payload(encrypt_text, &candidate.encrypt_key) {
                matched_credentials = candidate.clone();
                decrypted = Some(plain);
                break;
            }
        }
        decrypted.ok_or_else(|| {
            (
                StatusCode::FORBIDDEN,
                "飞书加密回调解密失败，请检查 Encrypt Key 配置。".to_string(),
            )
        })?
    } else {
        let header_app_id = extract_header_app_id(&outer_payload);
        if !header_app_id.is_empty() {
            if let Some(found) = candidates
                .iter()
                .find(|candidate| candidate.app_id == header_app_id)
            {
                matched_credentials = found.clone();
            }
        }
        outer_payload
    };

    let encrypt_key = matched_credentials.encrypt_key.trim();
    let is_url_verification = payload.get("type").and_then(Value::as_str)
        == Some("url_verification")
        || payload
            .get("challenge")
            .and_then(Value::as_str)
            .is_some_and(|value| !value.is_empty());
    if !encrypt_key.is_empty() && (!signature.is_empty() || !is_url_verification) {
        if !verify_feishu_signature(
            timestamp,
            nonce,
            encrypt_key,
            raw_body,
            signature,
            MAX_SIGNATURE_SKEW_SECONDS,
        ) {
            return Err((
                StatusCode::FORBIDDEN,
                "飞书回调签名校验失败或请求已过期。".to_string(),
            ));
        }
    }

    let expected_token = matched_credentials.verification_token.trim();
    if !expected_token.is_empty() {
        let received_token = extract_verification_token(&payload);
        if received_token.is_empty()
            || !constant_time_equal(expected_token.as_bytes(), received_token.as_bytes())
        {
            return Err((
                StatusCode::FORBIDDEN,
                "飞书回调 Verification Token 校验失败。".to_string(),
            ));
        }
    }

    Ok((payload, matched_credentials))
}
