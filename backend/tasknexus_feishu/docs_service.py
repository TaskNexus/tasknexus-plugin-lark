from __future__ import annotations

import re
from typing import Any
from urllib.parse import urlparse

import requests

from .config_schema import DOMAIN_FEISHU, resolve_effective_feishu_credentials, resolve_feishu_endpoints
from .feishu_api import FeishuApiError, require_tenant_access_token
from .oauth import get_feishu_user_credentials

DOCX_URL_PATTERN = re.compile(r"/docx/([A-Za-z0-9_-]+)")
WIKI_URL_PATTERN = re.compile(r"/wiki/([A-Za-z0-9_-]+)")


def _resolve_open_base_url(project=None) -> str:
    credentials = resolve_effective_feishu_credentials(project)
    endpoints = credentials.get("endpoints") or resolve_feishu_endpoints(credentials.get("domain", DOMAIN_FEISHU))
    return str(endpoints["open_base_url"]).rstrip("/")


def _resolve_access_token(project, user) -> str:
    if user is not None:
        try:
            user_creds = get_feishu_user_credentials(user, project)
            token = str((user_creds or {}).get("access_token") or "").strip()
            if token:
                return token
        except Exception:
            pass
    return require_tenant_access_token(project=project)


def _parse_doc_reference(raw_ref: str) -> tuple[str, str]:
    text = str(raw_ref or "").strip()
    if not text:
        raise ValueError("飞书文档链接或 Token 不能为空。")
    docx_match = DOCX_URL_PATTERN.search(text)
    if docx_match:
        return "docx", docx_match.group(1)
    wiki_match = WIKI_URL_PATTERN.search(text)
    if wiki_match:
        return "wiki", wiki_match.group(1)
    parsed = urlparse(text)
    if parsed.scheme in {"http", "https"}:
        parts = [part for part in parsed.path.split("/") if part]
        if len(parts) >= 2:
            return parts[-2], parts[-1]
    return "docx", text


def _resolve_wiki_node(base_url: str, token: str, wiki_token: str) -> tuple[str, str, str]:
    response = requests.get(
        f"{base_url}/wiki/v2/spaces/get_node",
        headers={"Authorization": f"Bearer {token}"},
        params={"token": wiki_token},
        timeout=15,
    )
    data = response.json()
    if response.status_code != 200 or data.get("code") != 0:
        raise FeishuApiError(f"解析飞书知识库节点失败：{data.get('msg') or response.text[:200]}")
    node = (data.get("data") or {}).get("node") or {}
    obj_token = str(node.get("obj_token") or "").strip()
    obj_type = str(node.get("obj_type") or "docx").strip()
    title = str(node.get("title") or "").strip()
    if not obj_token:
        raise FeishuApiError("飞书知识库节点未返回文档 obj_token。")
    return obj_type, obj_token, title


def fetch_document_content(*, project, user, document_url_or_token: str) -> dict[str, Any]:
    base_url = _resolve_open_base_url(project)
    access_token = _resolve_access_token(project, user)
    ref_type, ref_token = _parse_doc_reference(document_url_or_token)

    title = ""
    obj_type = ref_type
    obj_token = ref_token
    if ref_type == "wiki":
        obj_type, obj_token, title = _resolve_wiki_node(base_url, access_token, ref_token)

    if obj_type not in {"docx", "doc"}:
        raise ValueError(f"暂不支持同步飞书 {obj_type} 类型节点，仅支持云文档（docx）。")

    if not title:
        meta_resp = requests.get(
            f"{base_url}/docx/v1/documents/{obj_token}",
            headers={"Authorization": f"Bearer {access_token}"},
            timeout=15,
        )
        if meta_resp.status_code == 200:
            meta_data = meta_resp.json()
            if meta_data.get("code") == 0:
                title = str(((meta_data.get("data") or {}).get("document") or {}).get("title") or "").strip()

    content_resp = requests.get(
        f"{base_url}/docx/v1/documents/{obj_token}/raw_content",
        headers={"Authorization": f"Bearer {access_token}"},
        timeout=20,
    )
    content_data = content_resp.json()
    if content_resp.status_code != 200 or content_data.get("code") != 0:
        raise FeishuApiError(f"读取飞书文档内容失败：{content_data.get('msg') or content_resp.text[:200]}")

    content = str((content_data.get("data") or {}).get("content") or "").strip()
    return {
        "token": obj_token,
        "obj_type": obj_type,
        "title": title or obj_token,
        "content": content,
        "url": document_url_or_token,
    }


def list_wiki_children(
    *,
    project,
    user,
    space_id: str,
    parent_node_token: str = "",
) -> list[dict[str, Any]]:
    base_url = _resolve_open_base_url(project)
    access_token = _resolve_access_token(project, user)
    params: dict[str, Any] = {"page_size": 50}
    if parent_node_token:
        params["parent_node_token"] = parent_node_token
    response = requests.get(
        f"{base_url}/wiki/v2/spaces/{space_id}/nodes",
        headers={"Authorization": f"Bearer {access_token}"},
        params=params,
        timeout=15,
    )
    data = response.json()
    if response.status_code != 200 or data.get("code") != 0:
        raise FeishuApiError(f"获取飞书知识库节点列表失败：{data.get('msg') or response.text[:200]}")

    items = (data.get("data") or {}).get("items") or []
    return [
        {
            "node_token": str(item.get("node_token") or ""),
            "obj_token": str(item.get("obj_token") or ""),
            "obj_type": str(item.get("obj_type") or ""),
            "title": str(item.get("title") or "未命名节点"),
            "has_child": bool(item.get("has_child", False)),
        }
        for item in items
        if isinstance(item, dict)
    ]
