import base64
import hashlib
import hmac
import json
import logging
import time

from django.core.cache import cache
import requests

from .config_schema import (
    DOMAIN_FEISHU,
    URGENT_MODE_APP,
    URGENT_MODE_PHONE,
    URGENT_MODE_SMS,
    build_chat_applink,
    resolve_effective_feishu_credentials,
    resolve_feishu_endpoints,
)

logger = logging.getLogger("django")

TENANT_TOKEN_CACHE_PREFIX = "tasknexus:feishu:tenant_token:"
TENANT_TOKEN_TTL_SECONDS = 5400
CHATS_CACHE_PREFIX = "tasknexus:feishu:chats:"
CHATS_CACHE_TTL_SECONDS = 60
USERS_CACHE_PREFIX = "tasknexus:feishu:visible_users:"
USERS_CACHE_TTL_SECONDS = 120
EMAIL_MAP_CACHE_PREFIX = "tasknexus:feishu:email_open_id:"
EMAIL_MAP_CACHE_TTL_SECONDS = 600
MAX_FILE_UPLOAD_BYTES = 30 * 1024 * 1024
VALID_FILE_TYPES = {"opus", "mp4", "pdf", "doc", "xls", "ppt", "stream"}


class FeishuApiError(Exception):
    pass


def _resolve_credentials_and_base_url(
    project=None,
    credentials: dict | None = None,
) -> tuple[dict, str]:
    resolved = credentials if isinstance(credentials, dict) else resolve_effective_feishu_credentials(project)
    endpoints = resolved.get("endpoints") or resolve_feishu_endpoints(resolved.get("domain", DOMAIN_FEISHU))
    return resolved, endpoints["open_base_url"]


def get_tenant_access_token(
    force_refresh: bool = False,
    *,
    project=None,
    credentials: dict | None = None,
) -> tuple[str | None, str | None]:
    resolved, base_url = _resolve_credentials_and_base_url(project=project, credentials=credentials)
    app_id = str(resolved.get("app_id") or "").strip()
    app_secret = str(resolved.get("app_secret") or "").strip()
    domain = str(resolved.get("domain") or DOMAIN_FEISHU)

    if not app_id or not app_secret:
        return None, "飞书 App ID 或 App Secret 未配置，请在飞书插件配置页中完成配置。"

    cache_key = f"{TENANT_TOKEN_CACHE_PREFIX}{domain}:{app_id}"
    if not force_refresh and credentials is None:
        cached = cache.get(cache_key)
        if cached:
            return str(cached), None

    try:
        response = requests.post(
            f"{base_url}/auth/v3/tenant_access_token/internal",
            json={"app_id": app_id, "app_secret": app_secret},
            timeout=10,
        )
        data = response.json()
    except Exception as exc:
        return None, f"请求飞书认证接口异常：{exc}"

    if data.get("code") != 0:
        return None, f"获取飞书 Token 失败：{data.get('msg') or response.text[:200]}"

    token = str(data.get("tenant_access_token") or "").strip()
    if not token:
        return None, "飞书返回空的 tenant_access_token。"

    expire = int(data.get("expire") or TENANT_TOKEN_TTL_SECONDS)
    if credentials is None:
        cache.set(cache_key, token, timeout=max(60, min(expire - 300, TENANT_TOKEN_TTL_SECONDS)))
    return token, None


def require_tenant_access_token(*, project=None, credentials: dict | None = None) -> str:
    token, error = get_tenant_access_token(project=project, credentials=credentials)
    if error or not token:
        raise FeishuApiError(error or "无法获取飞书访问令牌。")
    return token


def fetch_bot_info(credentials: dict) -> dict:
    _, base_url = _resolve_credentials_and_base_url(credentials=credentials)
    token = require_tenant_access_token(credentials=credentials)
    response = requests.get(
        f"{base_url}/bot/v3/info",
        headers={"Authorization": f"Bearer {token}"},
        timeout=10,
    )
    data = response.json()
    if response.status_code != 200 or data.get("code") != 0:
        raise FeishuApiError(
            f"获取飞书机器人信息失败（请确认应用已启用机器人能力）：{data.get('msg') or response.text[:200]}"
        )
    bot = data.get("bot") if isinstance(data.get("bot"), dict) else {}
    return {
        "app_name": str(bot.get("app_name") or "").strip(),
        "avatar_url": str(bot.get("avatar_url") or "").strip(),
        "open_id": str(bot.get("open_id") or "").strip(),
        "activate_status": bot.get("activate_status"),
    }


MAX_CARD_QRCODE_LINKS = 6
MAX_HEADER_TEXT_TAGS = 3
COMPACT_FIELD_MAX_DISPLAY_WIDTH = 20

FEISHU_TEXT_TAG_COLOR_MAP = {
    "grey": "neutral",
    "gray": "neutral",
}

FEISHU_ICON_TOKEN_MAP = {
    "close-circle_outlined": "warning_outlined",
    "stop_outlined": "info_outlined",
}


def _normalize_feishu_text_tag_color(color: str) -> str:
    cleaned = str(color or "").strip().lower()
    return FEISHU_TEXT_TAG_COLOR_MAP.get(cleaned, cleaned or "blue")


def _normalize_feishu_icon_token(token: str) -> str:
    cleaned = str(token or "").strip()
    return FEISHU_ICON_TOKEN_MAP.get(cleaned, cleaned)


def _normalize_markdown_tag_colors(content: str) -> str:
    return (
        content.replace("<text_tag color='grey'>", "<text_tag color='neutral'>")
        .replace('<text_tag color="grey">', '<text_tag color="neutral">')
        .replace("<text_tag color='gray'>", "<text_tag color='neutral'>")
        .replace('<text_tag color="gray">', '<text_tag color="neutral">')
    )


def _estimate_display_width(text: str) -> int:
    cleaned = str(text or "").replace("`", "").strip()
    return sum(1 if ord(char) < 128 else 2 for char in cleaned)


def _is_compact_field(label: str, value: str) -> bool:
    if "\n" in value or "](" in value or "<text_tag" in value:
        return False
    return (
        _estimate_display_width(label) + 2 + _estimate_display_width(value)
        <= COMPACT_FIELD_MAX_DISPLAY_WIDTH
    )


def _format_field_markdown(field: dict) -> str:
    label = str(field.get("label") or "").strip()
    value = _normalize_markdown_tag_colors(str(field.get("value") or "").strip())
    if label:
        return f"<font color='grey'>{label}</font> {value}"
    return value


def _build_compact_fields_elements(fields: list[dict]) -> list[dict]:
    elements: list[dict] = []
    compact_buffer: list[dict] = []
    full_buffer: list[str] = []

    def flush_full() -> None:
        if full_buffer:
            elements.append({"tag": "markdown", "content": "\n".join(full_buffer)})
            full_buffer.clear()

    def flush_compact() -> None:
        if not compact_buffer:
            return
        index = 0
        while index + 1 < len(compact_buffer):
            left_field = compact_buffer[index]
            right_field = compact_buffer[index + 1]
            elements.append(
                {
                    "tag": "column_set",
                    "flex_mode": "bisect",
                    "horizontal_spacing": "8px",
                    "columns": [
                        {
                            "tag": "column",
                            "width": "weighted",
                            "weight": 1,
                            "vertical_align": "top",
                            "elements": [
                                {
                                    "tag": "markdown",
                                    "content": _format_field_markdown(left_field),
                                }
                            ],
                        },
                        {
                            "tag": "column",
                            "width": "weighted",
                            "weight": 1,
                            "vertical_align": "top",
                            "elements": [
                                {
                                    "tag": "markdown",
                                    "content": _format_field_markdown(right_field),
                                }
                            ],
                        },
                    ],
                }
            )
            index += 2
        if index < len(compact_buffer):
            full_buffer.append(_format_field_markdown(compact_buffer[index]))
        compact_buffer.clear()

    for raw_field in fields:
        if not isinstance(raw_field, dict):
            continue
        label = str(raw_field.get("label") or "").strip()
        value = str(raw_field.get("value") or "").strip()
        if not label and not value:
            continue
        if _is_compact_field(label, value):
            flush_full()
            compact_buffer.append({"label": label, "value": value})
        else:
            flush_compact()
            full_buffer.append(_format_field_markdown({"label": label, "value": value}))

    flush_compact()
    flush_full()
    return elements


def _build_single_qrcode_hero_element(link: dict) -> dict:
    left_elements: list[dict] = []
    subtitle = str(link.get("subtitle") or "").strip()
    caption = str(link.get("qrcode_caption") or "").strip() or "扫码安装"
    if subtitle:
        left_elements.append(
            {
                "tag": "markdown",
                "text_size": "notation",
                "content": f"**{subtitle}**  <font color='grey'>{caption}</font>",
            }
        )
    else:
        left_elements.append(
            {
                "tag": "markdown",
                "text_size": "notation",
                "content": f"<font color='grey'>{caption}</font>",
            }
        )
    left_elements.append(
        {
            "tag": "button",
            "text": {"tag": "plain_text", "content": str(link.get("label") or "下载安装包 →")},
            "type": "primary_filled",
            "size": "small",
            "width": "fill",
            "behaviors": [{"type": "open_url", "default_url": str(link["url"])}],
        }
    )
    right_elements: list[dict] = [
        {
            "tag": "img",
            "img_key": str(link["img_key"]),
            "alt": {"tag": "plain_text", "content": str(link.get("label") or "扫码下载")},
            "scale_type": "crop_center",
            "size": "76px 76px",
            "corner_radius": "6px",
            "preview": True,
        },
    ]
    return {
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
                "elements": left_elements,
            },
            {
                "tag": "column",
                "width": "80px",
                "vertical_align": "center",
                "elements": right_elements,
            },
        ],
    }


def _build_multi_qrcode_grid_elements(qr_links: list[dict]) -> list[dict]:
    rows: list[dict] = []
    for row_start in range(0, len(qr_links), 3):
        row_items = qr_links[row_start : row_start + 3]
        columns: list[dict] = []
        for item in row_items:
            label = str(item.get("label") or "扫码下载").strip()
            url = str(item["url"])
            column_elements: list[dict] = [
                {
                    "tag": "img",
                    "img_key": str(item["img_key"]),
                    "alt": {"tag": "plain_text", "content": label},
                    "scale_type": "crop_center",
                    "size": "68px 68px",
                    "corner_radius": "6px",
                    "preview": True,
                },
                {
                    "tag": "markdown",
                    "text_align": "center",
                    "text_size": "notation",
                    "content": f"[{label}]({url})",
                },
            ]
            subtitle = str(item.get("subtitle") or "").strip()
            if subtitle:
                column_elements.append(
                    {
                        "tag": "markdown",
                        "text_align": "center",
                        "text_size": "notation",
                        "content": f"<font color='grey'>{subtitle}</font>",
                    }
                )
            columns.append(
                {
                    "tag": "column",
                    "width": "weighted",
                    "weight": 1,
                    "background_style": "grey-100",
                    "padding": "6px 6px 6px 6px",
                    "vertical_align": "top",
                    "vertical_spacing": "2px",
                    "elements": column_elements,
                }
            )
        if len(row_items) == 3:
            flex_mode = "trisect"
        elif len(row_items) == 2:
            flex_mode = "bisect"
        else:
            flex_mode = "none"
        rows.append(
            {
                "tag": "column_set",
                "flex_mode": flex_mode,
                "horizontal_spacing": "6px",
                "columns": columns,
            }
        )
    return rows


def build_markdown_card(
    title: str,
    content: str,
    template: str = "blue",
    image_key: str = "",
    alt_text: str = "",
    custom_width: int | None = None,
    detail_url: str = "",
    detail_button_text: str = "查看详情",
    *,
    subtitle: str = "",
    status_tag: str = "",
    status_tag_color: str = "",
    icon_token: str = "",
    summary: str = "",
    tags: list[dict] | None = None,
    fields: list[dict] | None = None,
    extra_content: str = "",
    links: list[dict] | None = None,
    error_summary: str = "",
    footer_left: str = "",
    footer_right: str = "",
    include_detail_button: bool = True,
    width_mode: str = "compact",
) -> dict:
    qr_links: list[dict] = []
    plain_links: list[dict] = []
    for raw_link in links or []:
        if not isinstance(raw_link, dict):
            continue
        url = str(raw_link.get("url") or "").strip()
        if not url:
            continue
        img_key = str(raw_link.get("img_key") or "").strip()
        if raw_link.get("show_qrcode") and img_key and len(qr_links) < MAX_CARD_QRCODE_LINKS:
            qr_links.append({**raw_link, "url": url, "img_key": img_key})
        else:
            plain_links.append({**raw_link, "url": url})

    clean_status_tag = str(status_tag or "").strip()
    header_text_tags: list[dict] = []
    overflow_tags: list[dict] = []
    seen_header_tag_texts: set[str] = {clean_status_tag} if clean_status_tag else set()
    max_custom_header_tags = MAX_HEADER_TEXT_TAGS - (1 if clean_status_tag else 0)

    for raw_tag in tags or []:
        if not isinstance(raw_tag, dict):
            continue
        tag_text = str(raw_tag.get("text") or "").strip()
        if not tag_text or tag_text in seen_header_tag_texts:
            continue
        tag_color = _normalize_feishu_text_tag_color(raw_tag.get("color") or "blue")
        if len(header_text_tags) < max_custom_header_tags:
            seen_header_tag_texts.add(tag_text)
            header_text_tags.append(
                {
                    "tag": "text_tag",
                    "text": {"tag": "plain_text", "content": tag_text},
                    "color": tag_color,
                }
            )
        else:
            overflow_tags.append({"text": tag_text, "color": tag_color})

    if clean_status_tag:
        header_text_tags.append(
            {
                "tag": "text_tag",
                "text": {"tag": "plain_text", "content": clean_status_tag},
                "color": _normalize_feishu_text_tag_color(status_tag_color or template or "blue"),
            }
        )

    elements: list[dict] = []
    if len(qr_links) == 1:
        elements.append(_build_single_qrcode_hero_element(qr_links[0]))

    if overflow_tags:
        elements.append(
            {
                "tag": "markdown",
                "text_size": "notation",
                "content": " ".join(
                    f"<text_tag color='{item['color']}'>{item['text']}</text_tag>"
                    for item in overflow_tags
                ),
            }
        )

    structured_fields = [item for item in (fields or []) if isinstance(item, dict)]
    if structured_fields or tags is not None:
        if structured_fields:
            elements.extend(_build_compact_fields_elements(structured_fields))
        clean_extra = str(extra_content or "").strip()
        if clean_extra:
            elements.append(
                {
                    "tag": "markdown",
                    "content": _normalize_markdown_tag_colors(clean_extra),
                }
            )
    elif content:
        elements.append(
            {
                "tag": "markdown",
                "content": _normalize_markdown_tag_colors(content),
            }
        )

    if len(qr_links) >= 2:
        elements.extend(_build_multi_qrcode_grid_elements(qr_links))

    if plain_links:
        link_tokens = [
            f"[{str(item.get('label') or '打开链接').strip()}]({item['url']})"
            for item in plain_links
        ]
        elements.append(
            {
                "tag": "markdown",
                "text_size": "notation",
                "content": " · ".join(link_tokens),
            }
        )

    if image_key:
        image_element: dict = {
            "tag": "img",
            "img_key": image_key,
            "alt": {"tag": "plain_text", "content": alt_text or "图片"},
        }
        if custom_width is not None:
            image_element["custom_width"] = max(278, min(580, int(custom_width)))
        elements.append(image_element)

    clean_error_summary = str(error_summary or "").strip()
    if clean_error_summary:
        elements.append(
            {
                "tag": "collapsible_panel",
                "expanded": False,
                "padding": "6px 10px 6px 10px",
                "header": {
                    "title": {"tag": "plain_text", "content": "查看报错摘要"}
                },
                "border": {"color": "red", "corner_radius": "6px"},
                "elements": [{"tag": "markdown", "content": f"```\n{clean_error_summary}\n```"}],
            }
        )

    clean_footer_left = str(footer_left or "").strip()
    clean_footer_right = str(footer_right or "").strip()
    show_detail = bool(include_detail_button and detail_url)
    if show_detail or clean_footer_left or clean_footer_right:
        elements.append({"tag": "hr"})
        footer_columns: list[dict] = []
        if show_detail:
            footer_meta = " · ".join(
                part for part in (clean_footer_left, clean_footer_right) if part
            )
            if footer_meta:
                footer_columns.append(
                    {
                        "tag": "column",
                        "width": "weighted",
                        "weight": 1,
                        "vertical_align": "center",
                        "elements": [
                            {
                                "tag": "markdown",
                                "text_size": "notation",
                                "content": f"<font color='grey'>{footer_meta}</font>",
                            }
                        ],
                    }
                )
            footer_columns.append(
                {
                    "tag": "column",
                    "width": "auto",
                    "vertical_align": "center",
                    "elements": [
                        {
                            "tag": "button",
                            "text": {"tag": "plain_text", "content": detail_button_text},
                            "type": "default",
                            "size": "small",
                            "behaviors": [{"type": "open_url", "default_url": detail_url}],
                        }
                    ],
                }
            )
        else:
            if clean_footer_left:
                footer_columns.append(
                    {
                        "tag": "column",
                        "width": "weighted",
                        "weight": 1,
                        "vertical_align": "center",
                        "elements": [
                            {
                                "tag": "markdown",
                                "text_size": "notation",
                                "content": f"<font color='grey'>{clean_footer_left}</font>",
                            }
                        ],
                    }
                )
            if clean_footer_right:
                footer_columns.append(
                    {
                        "tag": "column",
                        "width": "auto",
                        "vertical_align": "center",
                        "elements": [
                            {
                                "tag": "markdown",
                                "text_align": "right",
                                "text_size": "notation",
                                "content": f"<font color='grey'>{clean_footer_right}</font>",
                            }
                        ],
                    }
                )
        elements.append(
            {
                "tag": "column_set",
                "flex_mode": "none",
                "horizontal_spacing": "8px",
                "columns": footer_columns,
            }
        )

    header: dict = {
        "title": {"tag": "plain_text", "content": title},
        "template": template or "blue",
        "padding": "8px 12px 8px 12px",
    }
    clean_subtitle = str(subtitle or "").strip()
    if clean_subtitle:
        header["subtitle"] = {"tag": "plain_text", "content": clean_subtitle}
    clean_icon_token = _normalize_feishu_icon_token(icon_token)
    if clean_icon_token:
        header["icon"] = {
            "tag": "standard_icon",
            "token": clean_icon_token,
            "color": _normalize_feishu_text_tag_color(template or "blue"),
        }
    if header_text_tags:
        header["text_tag_list"] = header_text_tags

    card_config: dict = {
        "update_multi": True,
        "width_mode": width_mode or "compact",
    }
    clean_summary = str(summary or "").strip()
    if clean_summary:
        card_config["summary"] = {"content": clean_summary}

    return {
        "schema": "2.0",
        "config": card_config,
        "header": header,
        "body": {
            "padding": "8px 12px 8px 12px",
            "vertical_spacing": "6px",
            "elements": elements,
        },
    }


def send_interactive_card(
    receive_id_type: str,
    receive_id: str,
    card: dict,
    uuid_key: str | None = None,
    access_token: str | None = None,
    *,
    project=None,
    credentials: dict | None = None,
) -> dict:
    resolved, base_url = _resolve_credentials_and_base_url(project=project, credentials=credentials)
    token = access_token or require_tenant_access_token(credentials=resolved)
    payload: dict = {
        "receive_id": receive_id,
        "msg_type": "interactive",
        "content": json.dumps(card, ensure_ascii=False),
    }
    if uuid_key:
        payload["uuid"] = uuid_key

    response = requests.post(
        f"{base_url}/im/v1/messages",
        params={"receive_id_type": receive_id_type},
        headers={
            "Authorization": f"Bearer {token}",
            "Content-Type": "application/json; charset=utf-8",
        },
        json=payload,
        timeout=10,
    )
    data = response.json()
    if response.status_code != 200 or data.get("code") != 0:
        raise FeishuApiError(
            f"发送飞书消息失败（{receive_id_type}={receive_id}）：{data.get('msg') or response.text[:200]}"
        )
    return data.get("data") if isinstance(data.get("data"), dict) else {}


def reply_interactive_card(
    parent_message_id: str,
    card: dict,
    *,
    reply_in_thread: bool = True,
    uuid_key: str | None = None,
    access_token: str | None = None,
    project=None,
    credentials: dict | None = None,
) -> dict:
    resolved, base_url = _resolve_credentials_and_base_url(project=project, credentials=credentials)
    token = access_token or require_tenant_access_token(credentials=resolved)
    payload: dict = {
        "msg_type": "interactive",
        "content": json.dumps(card, ensure_ascii=False),
        "reply_in_thread": bool(reply_in_thread),
    }
    if uuid_key:
        payload["uuid"] = uuid_key

    response = requests.post(
        f"{base_url}/im/v1/messages/{parent_message_id}/reply",
        headers={
            "Authorization": f"Bearer {token}",
            "Content-Type": "application/json; charset=utf-8",
        },
        json=payload,
        timeout=10,
    )
    data = response.json()
    if response.status_code != 200 or data.get("code") != 0:
        raise FeishuApiError(
            f"回复飞书消息失败（message_id={parent_message_id}）：{data.get('msg') or response.text[:200]}"
        )
    return data.get("data") if isinstance(data.get("data"), dict) else {}


def update_card_message(
    message_id: str,
    card: dict,
    access_token: str | None = None,
    *,
    project=None,
    credentials: dict | None = None,
) -> None:
    resolved, base_url = _resolve_credentials_and_base_url(project=project, credentials=credentials)
    token = access_token or require_tenant_access_token(credentials=resolved)
    response = requests.patch(
        f"{base_url}/im/v1/messages/{message_id}",
        headers={
            "Authorization": f"Bearer {token}",
            "Content-Type": "application/json; charset=utf-8",
        },
        json={
            "msg_type": "interactive",
            "content": json.dumps(card, ensure_ascii=False),
        },
        timeout=10,
    )
    data = response.json()
    if response.status_code != 200 or data.get("code") != 0:
        logger.warning(
            "更新飞书卡片失败 message_id=%s: %s",
            message_id,
            data.get("msg") or response.text[:200],
        )


def send_urgent_notification(
    message_id: str,
    open_ids: list[str],
    urgent_type: str = URGENT_MODE_APP,
    *,
    access_token: str | None = None,
    project=None,
    credentials: dict | None = None,
) -> dict:
    cleaned_ids = [str(item or "").strip() for item in open_ids if str(item or "").strip()]
    if not message_id or not cleaned_ids:
        return {"skipped": True}
    endpoint_map = {
        URGENT_MODE_APP: "urgent_app",
        URGENT_MODE_SMS: "urgent_sms",
        URGENT_MODE_PHONE: "urgent_phone",
    }
    endpoint_action = endpoint_map.get(str(urgent_type or "").strip().lower())
    if not endpoint_action:
        return {"skipped": True}

    resolved, base_url = _resolve_credentials_and_base_url(project=project, credentials=credentials)
    token = access_token or require_tenant_access_token(credentials=resolved)
    response = requests.patch(
        f"{base_url}/im/v1/messages/{message_id}/{endpoint_action}",
        params={"user_id_type": "open_id"},
        headers={
            "Authorization": f"Bearer {token}",
            "Content-Type": "application/json; charset=utf-8",
        },
        json={"user_id_list": cleaned_ids},
        timeout=10,
    )
    data = response.json()
    if response.status_code != 200 or data.get("code") != 0:
        raise FeishuApiError(
            f"发送飞书加急提醒失败（{endpoint_action}，需开通 im:message.urgent 权限）："
            f"{data.get('msg') or response.text[:200]}"
        )
    return data.get("data") if isinstance(data.get("data"), dict) else {}


def send_custom_webhook_card(
    webhook_url: str,
    card: dict,
    webhook_secret: str = "",
) -> dict:
    normalized_url = str(webhook_url or "").strip()
    if not normalized_url:
        raise FeishuApiError("飞书群机器人 Webhook 地址不能为空。")
    payload: dict = {"msg_type": "interactive", "card": card}
    secret = str(webhook_secret or "").strip()
    if secret:
        timestamp = str(int(time.time()))
        string_to_sign = f"{timestamp}\n{secret}"
        hmac_code = hmac.new(
            string_to_sign.encode("utf-8"),
            digestmod=hashlib.sha256,
        ).digest()
        payload["timestamp"] = timestamp
        payload["sign"] = base64.b64encode(hmac_code).decode("utf-8")

    response = requests.post(
        normalized_url,
        headers={"Content-Type": "application/json; charset=utf-8"},
        json=payload,
        timeout=10,
    )
    data = response.json()
    code = data.get("code", data.get("StatusCode", 0))
    if response.status_code != 200 or code != 0:
        raise FeishuApiError(
            f"发送飞书群机器人 Webhook 卡片失败：{data.get('msg') or data.get('StatusMessage') or response.text[:200]}"
        )
    return data


def upload_feishu_image(
    image_bytes: bytes,
    filename: str = "image.png",
    image_type: str = "message",
    *,
    access_token: str | None = None,
    project=None,
    credentials: dict | None = None,
) -> str:
    if not image_bytes:
        raise FeishuApiError("上传的图片内容不能为空。")
    resolved, base_url = _resolve_credentials_and_base_url(project=project, credentials=credentials)
    token = access_token or require_tenant_access_token(credentials=resolved)
    response = requests.post(
        f"{base_url}/im/v1/images",
        headers={"Authorization": f"Bearer {token}"},
        data={"image_type": image_type},
        files={"image": (filename, image_bytes)},
        timeout=20,
    )
    data = response.json()
    if response.status_code != 200 or data.get("code") != 0:
        raise FeishuApiError(
            f"上传飞书图片失败（需开通 im:resource 权限）：{data.get('msg') or response.text[:200]}"
        )
    image_key = str((data.get("data") or {}).get("image_key") or "").strip()
    if not image_key:
        raise FeishuApiError("飞书未返回 image_key。")
    return image_key


def _infer_feishu_file_type(filename: str, requested_type: str = "") -> str:
    normalized = str(requested_type or "").strip().lower()
    if normalized in VALID_FILE_TYPES:
        return normalized
    lowered = str(filename or "").strip().lower()
    if lowered.endswith(".pdf"):
        return "pdf"
    if lowered.endswith((".doc", ".docx")):
        return "doc"
    if lowered.endswith((".xls", ".xlsx")):
        return "xls"
    if lowered.endswith((".ppt", ".pptx")):
        return "ppt"
    if lowered.endswith(".mp4"):
        return "mp4"
    if lowered.endswith(".opus"):
        return "opus"
    return "stream"


def upload_feishu_file(
    file_bytes: bytes,
    filename: str,
    file_type: str = "",
    *,
    access_token: str | None = None,
    project=None,
    credentials: dict | None = None,
) -> str:
    if not file_bytes:
        raise FeishuApiError("上传的文件内容不能为空。")
    if len(file_bytes) > MAX_FILE_UPLOAD_BYTES:
        raise FeishuApiError("飞书 IM 文件上传大小不能超过 30 MB。")
    resolved, base_url = _resolve_credentials_and_base_url(project=project, credentials=credentials)
    token = access_token or require_tenant_access_token(credentials=resolved)
    resolved_type = _infer_feishu_file_type(filename, file_type)
    response = requests.post(
        f"{base_url}/im/v1/files",
        headers={"Authorization": f"Bearer {token}"},
        data={"file_type": resolved_type, "file_name": filename},
        files={"file": (filename, file_bytes)},
        timeout=30,
    )
    data = response.json()
    if response.status_code != 200 or data.get("code") != 0:
        raise FeishuApiError(
            f"上传飞书文件失败（需开通 im:resource 权限）：{data.get('msg') or response.text[:200]}"
        )
    file_key = str((data.get("data") or {}).get("file_key") or "").strip()
    if not file_key:
        raise FeishuApiError("飞书未返回 file_key。")
    return file_key


def send_file_message(
    receive_id_type: str,
    receive_id: str,
    file_key: str,
    *,
    access_token: str | None = None,
    project=None,
    credentials: dict | None = None,
) -> dict:
    resolved, base_url = _resolve_credentials_and_base_url(project=project, credentials=credentials)
    token = access_token or require_tenant_access_token(credentials=resolved)
    response = requests.post(
        f"{base_url}/im/v1/messages",
        params={"receive_id_type": receive_id_type},
        headers={
            "Authorization": f"Bearer {token}",
            "Content-Type": "application/json; charset=utf-8",
        },
        json={
            "receive_id": receive_id,
            "msg_type": "file",
            "content": json.dumps({"file_key": file_key}, ensure_ascii=False),
        },
        timeout=10,
    )
    data = response.json()
    if response.status_code != 200 or data.get("code") != 0:
        raise FeishuApiError(
            f"发送飞书文件消息失败：{data.get('msg') or response.text[:200]}"
        )
    return data.get("data") if isinstance(data.get("data"), dict) else {}


def send_image_message(
    receive_id_type: str,
    receive_id: str,
    image_key: str,
    *,
    access_token: str | None = None,
    project=None,
    credentials: dict | None = None,
) -> dict:
    resolved, base_url = _resolve_credentials_and_base_url(project=project, credentials=credentials)
    token = access_token or require_tenant_access_token(credentials=resolved)
    response = requests.post(
        f"{base_url}/im/v1/messages",
        params={"receive_id_type": receive_id_type},
        headers={
            "Authorization": f"Bearer {token}",
            "Content-Type": "application/json; charset=utf-8",
        },
        json={
            "receive_id": receive_id,
            "msg_type": "image",
            "content": json.dumps({"image_key": image_key}, ensure_ascii=False),
        },
        timeout=10,
    )
    data = response.json()
    if response.status_code != 200 or data.get("code") != 0:
        raise FeishuApiError(
            f"发送飞书图片消息失败：{data.get('msg') or response.text[:200]}"
        )
    return data.get("data") if isinstance(data.get("data"), dict) else {}


def invalidate_feishu_chats_cache(app_id: str = "", domain: str = DOMAIN_FEISHU) -> None:
    if app_id:
        cache.delete(f"{CHATS_CACHE_PREFIX}{domain}:{app_id}")
        cache.delete(f"{CHATS_CACHE_PREFIX}feishu:{app_id}")
        cache.delete(f"{CHATS_CACHE_PREFIX}lark:{app_id}")


def fetch_visible_feishu_chats(
    *,
    project=None,
    credentials: dict | None = None,
    keyword: str = "",
    force_refresh: bool = False,
) -> dict:
    resolved, base_url = _resolve_credentials_and_base_url(project=project, credentials=credentials)
    app_id = str(resolved.get("app_id") or "").strip()
    app_secret = str(resolved.get("app_secret") or "").strip()
    domain = str(resolved.get("domain") or DOMAIN_FEISHU)
    if not app_id or not app_secret:
        return {
            "configured": False,
            "chats": [],
            "error": "飞书 App ID 或 App Secret 未配置。",
        }

    cache_key = f"{CHATS_CACHE_PREFIX}{domain}:{app_id}"
    all_chats = None if force_refresh else cache.get(cache_key)
    if all_chats is None:
        token, error = get_tenant_access_token(credentials=resolved)
        if error or not token:
            return {"configured": True, "chats": [], "error": error or "无法获取飞书令牌。"}

        headers = {"Authorization": f"Bearer {token}"}
        all_chats = []
        seen_ids: set[str] = set()
        page_token = None
        while True:
            params: dict = {"page_size": 100}
            if page_token:
                params["page_token"] = page_token
            response = requests.get(
                f"{base_url}/im/v1/chats",
                headers=headers,
                params=params,
                timeout=10,
            )
            data = response.json()
            if response.status_code != 200 or data.get("code") != 0:
                code = str(data.get("code") or "")
                hint = (
                    "请在飞书开放平台开通 im:chat:readonly 权限并将机器人拉入目标群聊"
                    if code == "99991672"
                    else ""
                )
                return {
                    "configured": True,
                    "chats": [],
                    "error": f"拉取飞书群聊列表失败：{data.get('msg') or response.text[:200]}",
                    "hint": hint,
                }
            for item in (data.get("data") or {}).get("items") or []:
                if not isinstance(item, dict):
                    continue
                chat_id = str(item.get("chat_id") or "").strip()
                if not chat_id or chat_id in seen_ids:
                    continue
                seen_ids.add(chat_id)
                all_chats.append(
                    {
                        "chat_id": chat_id,
                        "name": str(item.get("name") or "").strip() or chat_id,
                        "description": str(item.get("description") or "").strip(),
                        "avatar": str(item.get("avatar") or "").strip(),
                        "applink_url": build_chat_applink(chat_id, domain),
                    }
                )
            if (data.get("data") or {}).get("has_more"):
                page_token = (data.get("data") or {}).get("page_token")
                if not page_token:
                    break
            else:
                break
        all_chats.sort(key=lambda item: item["name"].lower())
        cache.set(cache_key, all_chats, timeout=CHATS_CACHE_TTL_SECONDS)

    needle = str(keyword or "").strip().lower()
    if needle:
        filtered = [
            chat
            for chat in all_chats
            if needle in chat["name"].lower()
            or needle in chat["chat_id"].lower()
            or needle in chat["description"].lower()
        ]
    else:
        filtered = list(all_chats)

    return {"configured": True, "chats": filtered}


def resolve_open_ids_by_emails(
    emails: list[str],
    *,
    project=None,
    credentials: dict | None = None,
) -> dict[str, str]:
    normalized_emails = list(
        dict.fromkeys(
            str(email or "").strip().lower()
            for email in emails
            if str(email or "").strip() and "@" in str(email)
        )
    )
    if not normalized_emails:
        return {}

    resolved, base_url = _resolve_credentials_and_base_url(project=project, credentials=credentials)
    if not resolved.get("auto_match_email", True):
        return {}
    app_id = str(resolved.get("app_id") or "").strip()
    app_secret = str(resolved.get("app_secret") or "").strip()
    domain = str(resolved.get("domain") or DOMAIN_FEISHU)
    if not app_id or not app_secret:
        return {}

    matched: dict[str, str] = {}
    missing: list[str] = []
    for email in normalized_emails:
        cache_key = f"{EMAIL_MAP_CACHE_PREFIX}{domain}:{app_id}:{email}"
        cached = cache.get(cache_key)
        if cached is not None:
            if cached:
                matched[email] = str(cached)
        else:
            missing.append(email)

    if not missing:
        return matched

    token, error = get_tenant_access_token(credentials=resolved)
    if error or not token:
        return matched

    headers = {
        "Authorization": f"Bearer {token}",
        "Content-Type": "application/json; charset=utf-8",
    }
    for offset in range(0, len(missing), 50):
        batch = missing[offset : offset + 50]
        try:
            response = requests.post(
                f"{base_url}/contact/v3/users/batch_get_id",
                params={"user_id_type": "open_id"},
                headers=headers,
                json={"emails": batch},
                timeout=10,
            )
            data = response.json()
        except Exception as exc:
            logger.warning("按邮箱批量解析飞书 Open ID 失败: %s", exc)
            break
        if response.status_code != 200 or data.get("code") != 0:
            logger.info(
                "飞书 batch_get_id 未返回结果（可能未开通 contact:user.id:readonly）: %s",
                data.get("msg") or response.text[:160],
            )
            break
        found_in_batch: dict[str, str] = {}
        for item in (data.get("data") or {}).get("user_list") or []:
            email_value = str(item.get("email") or "").strip().lower()
            user_id_value = str(item.get("user_id") or "").strip()
            if email_value and user_id_value:
                found_in_batch[email_value] = user_id_value
        for email in batch:
            open_id = found_in_batch.get(email, "")
            cache.set(
                f"{EMAIL_MAP_CACHE_PREFIX}{domain}:{app_id}:{email}",
                open_id,
                timeout=EMAIL_MAP_CACHE_TTL_SECONDS,
            )
            if open_id:
                matched[email] = open_id

    return matched


def extract_feishu_avatar_url(avatar_data) -> str:
    if isinstance(avatar_data, str):
        return avatar_data.strip()
    if isinstance(avatar_data, dict):
        for key in ("avatar_640", "avatar_240", "avatar_origin", "avatar_72", "avatar_big", "avatar_middle", "avatar_url", "avatar_thumb"):
            value = str(avatar_data.get(key) or "").strip()
            if value:
                return value
    return ""


def fetch_feishu_user_profile(
    open_id: str,
    *,
    project=None,
    credentials: dict | None = None,
) -> dict:
    normalized_open_id = str(open_id or "").strip()
    if not normalized_open_id:
        raise FeishuApiError("缺少飞书用户 open_id。")
    resolved, base_url = _resolve_credentials_and_base_url(project=project, credentials=credentials)
    token = require_tenant_access_token(credentials=resolved)
    response = requests.get(
        f"{base_url}/contact/v3/users/{normalized_open_id}",
        params={"user_id_type": "open_id"},
        headers={"Authorization": f"Bearer {token}"},
        timeout=10,
    )
    data = response.json()
    if response.status_code != 200 or data.get("code") != 0:
        raise FeishuApiError(
            f"获取飞书用户信息失败：{data.get('msg') or response.text[:200]}"
        )
    user_data = (data.get("data") or {}).get("user") or {}
    if not isinstance(user_data, dict):
        user_data = {}
    return {
        "open_id": str(user_data.get("open_id") or normalized_open_id).strip(),
        "union_id": str(user_data.get("union_id") or "").strip(),
        "name": str(user_data.get("name") or "").strip(),
        "avatar_url": extract_feishu_avatar_url(user_data.get("avatar")),
    }


def _normalize_users(items):
    result = []
    seen = set()
    for item in items or []:
        if not isinstance(item, dict):
            continue
        open_id = str(item.get("open_id") or "").strip()
        if not open_id or open_id in seen:
            continue
        seen.add(open_id)
        name = str(item.get("name") or "").strip() or open_id
        avatar_url = extract_feishu_avatar_url(item.get("avatar") or item.get("avatar_url"))
        entry = {"open_id": open_id, "name": name}
        if avatar_url:
            entry["avatar_url"] = avatar_url
        result.append(entry)
    return result


def _is_no_dept_authority(code, message):
    text = f"{code} {message}".lower()
    keywords = ("no dept authority", "no department authority", "无部门权限", "部门权限")
    return any(keyword in text for keyword in keywords)


def _fetch_users_by_department(base_url, headers, department_id, department_id_type=None):
    all_users = []
    page_token = None
    while True:
        params = {
            "department_id": department_id,
            "page_size": 50,
            "user_id_type": "open_id",
            "fetch_child": "true",
        }
        if department_id_type:
            params["department_id_type"] = department_id_type
        if page_token:
            params["page_token"] = page_token
        response = requests.get(
            f"{base_url}/contact/v3/users/find_by_department",
            headers=headers,
            params=params,
            timeout=10,
        )
        data = response.json()
        if data.get("code") != 0:
            return None, data
        items = data.get("data", {}).get("items", [])
        all_users.extend(_normalize_users(items))
        if data.get("data", {}).get("has_more"):
            page_token = data.get("data", {}).get("page_token")
            if not page_token:
                break
        else:
            break
    return all_users, None


def _fetch_contact_scopes(base_url, headers):
    response = requests.get(
        f"{base_url}/contact/v3/scopes",
        headers=headers,
        timeout=10,
    )
    data = response.json()
    if data.get("code") != 0:
        return None, data
    return data.get("data", {}) or {}, None


def _fetch_visible_department_roots(base_url, headers):
    page_token = None
    departments = []
    while True:
        params = {
            "department_id_type": "open_department_id",
            "fetch_child": "true",
            "page_size": 50,
        }
        if page_token:
            params["page_token"] = page_token
        response = requests.get(
            f"{base_url}/contact/v3/departments",
            headers=headers,
            params=params,
            timeout=10,
        )
        data = response.json()
        if data.get("code") != 0:
            return None, data
        for item in data.get("data", {}).get("items", []) or []:
            if not isinstance(item, dict):
                continue
            open_department_id = str(item.get("open_department_id") or "").strip()
            if not open_department_id:
                continue
            parent_open_department_id = str(item.get("open_parent_department_id") or "").strip()
            if not parent_open_department_id and isinstance(item.get("parent_department_ids"), list):
                for parent_id in item["parent_department_ids"]:
                    parent_str = str(parent_id).strip()
                    if parent_str.startswith("od-"):
                        parent_open_department_id = parent_str
                        break
            departments.append(
                {
                    "open_department_id": open_department_id,
                    "open_parent_department_id": parent_open_department_id,
                }
            )
        if data.get("data", {}).get("has_more"):
            page_token = data.get("data", {}).get("page_token")
            if not page_token:
                break
        else:
            break
    if not departments:
        return [], None
    all_ids = {department["open_department_id"] for department in departments}
    roots = []
    seen = set()
    for department in departments:
        department_id = department["open_department_id"]
        parent_id = department["open_parent_department_id"]
        if (not parent_id or parent_id not in all_ids) and department_id not in seen:
            roots.append(department_id)
            seen.add(department_id)
    return roots, None


def _list_scope_seed_departments(scope_data):
    department_ids = []
    open_department_ids = []
    for key in ("department_ids", "authed_department_ids"):
        for value in scope_data.get(key) or []:
            if isinstance(value, dict):
                if value.get("department_id"):
                    department_ids.append(str(value["department_id"]).strip())
                if value.get("open_department_id"):
                    open_department_ids.append(str(value["open_department_id"]).strip())
            elif str(value).strip():
                department_ids.append(str(value).strip())
    for key in ("open_department_ids", "authed_open_department_ids"):
        for value in scope_data.get(key) or []:
            if isinstance(value, dict):
                if value.get("open_department_id"):
                    open_department_ids.append(str(value["open_department_id"]).strip())
                if value.get("department_id"):
                    department_ids.append(str(value["department_id"]).strip())
            elif str(value).strip():
                open_department_ids.append(str(value).strip())
    result = []
    seen = set()
    for department_id in dict.fromkeys(open_department_ids):
        key = f"open_department_id:{department_id}"
        if key not in seen:
            seen.add(key)
            result.append((department_id, "open_department_id"))
    for department_id in dict.fromkeys(department_ids):
        department_type = "open_department_id" if department_id.startswith("od-") else "department_id"
        key = f"{department_type}:{department_id}"
        if key not in seen:
            seen.add(key)
            result.append((department_id, department_type))
    return result


def _extract_scope_users(scope_data):
    users = []
    for key in ("authed_open_users", "open_users"):
        for item in scope_data.get(key) or []:
            if isinstance(item, dict):
                users.append({"open_id": item.get("open_id"), "name": item.get("name") or item.get("open_id")})
    for key in ("open_ids", "authed_open_ids"):
        for open_id in scope_data.get(key) or []:
            cleaned = str(open_id).strip()
            if cleaned:
                users.append({"open_id": cleaned, "name": cleaned})
    return _normalize_users(users)


def fetch_visible_feishu_users(
    *,
    project=None,
    credentials: dict | None = None,
    force_refresh: bool = False,
) -> dict:
    resolved, base_url = _resolve_credentials_and_base_url(project=project, credentials=credentials)
    app_id = str(resolved.get("app_id") or "").strip()
    domain = str(resolved.get("domain") or DOMAIN_FEISHU)
    cache_key = f"{USERS_CACHE_PREFIX}{domain}:{app_id}"
    if app_id and not force_refresh:
        cached = cache.get(cache_key)
        if isinstance(cached, list):
            return {"configured": True, "users": cached}

    token, error = get_tenant_access_token(credentials=resolved)
    if error:
        return {"configured": bool(app_id), "users": [], "error": error}

    headers = {"Authorization": f"Bearer {token}"}
    all_users, fetch_error = _fetch_users_by_department(base_url, headers, department_id="0")
    if not fetch_error:
        normalized = _normalize_users(all_users)
        if app_id:
            cache.set(cache_key, normalized, timeout=USERS_CACHE_TTL_SECONDS)
        return {"configured": True, "users": normalized}

    code = fetch_error.get("code")
    message = fetch_error.get("msg", "未知错误")
    if str(code) == "99991672":
        return {
            "configured": True,
            "users": [],
            "error": "飞书应用缺少通讯录权限",
            "hint": "请在飞书开放平台开通 contact:contact.base:readonly 或 contact:user.id:readonly 权限，并发布新版本",
        }

    if _is_no_dept_authority(code, message):
        scope_data, scope_error = _fetch_contact_scopes(base_url, headers)
        if scope_error:
            return {
                "configured": True,
                "users": [],
                "error": "无法获取飞书通讯录授权范围",
                "hint": f"请检查飞书应用可见范围与通讯录权限后重试（{scope_error.get('msg', '')}）",
            }
        roots, roots_error = _fetch_visible_department_roots(base_url, headers)
        root_seeds = [(department_id, "open_department_id") for department_id in roots] if not roots_error else []
        scope_seeds = root_seeds or _list_scope_seed_departments(scope_data)
        if scope_seeds:
            merged_users = []
            fetch_errors = []
            for department_id, department_type in scope_seeds:
                scoped_users, scoped_error = _fetch_users_by_department(
                    base_url=base_url,
                    headers=headers,
                    department_id=department_id,
                    department_id_type=department_type,
                )
                if scoped_error:
                    fetch_errors.append(f"{department_type}:{department_id}:{scoped_error.get('msg')}")
                    continue
                merged_users.extend(scoped_users or [])
            merged_users = _normalize_users(merged_users)
            if merged_users:
                if app_id:
                    cache.set(cache_key, merged_users, timeout=USERS_CACHE_TTL_SECONDS)
                return {"configured": True, "users": merged_users}
            if fetch_errors:
                return {
                    "configured": True,
                    "users": [],
                    "error": "飞书用户递归拉取失败",
                    "hint": f"seeds={len(scope_seeds)}; " + "; ".join(fetch_errors[:3]),
                }
        users = _extract_scope_users(scope_data)
        if users:
            if app_id:
                cache.set(cache_key, users, timeout=USERS_CACHE_TTL_SECONDS)
            return {"configured": True, "users": users}
        return {
            "configured": True,
            "users": [],
            "error": "当前飞书应用可访问范围内没有可用用户",
            "hint": "请检查飞书应用可见范围是否包含目标部门/成员，并确认已发布新版本",
        }

    return {"configured": True, "users": [], "error": message}
