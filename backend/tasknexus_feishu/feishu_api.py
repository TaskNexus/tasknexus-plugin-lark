import io
import json
import logging

from django.core.cache import cache
import requests

from .config_schema import get_feishu_runtime_credentials

logger = logging.getLogger("django")

FEISHU_BASE_URL = "https://open.feishu.cn/open-apis"
TENANT_TOKEN_CACHE_PREFIX = "tasknexus:feishu:tenant_token:"
TENANT_TOKEN_TTL_SECONDS = 5400


class FeishuApiError(Exception):
    pass


def get_tenant_access_token(force_refresh: bool = False) -> tuple[str | None, str | None]:
    credentials = get_feishu_runtime_credentials()
    app_id = credentials["app_id"]
    app_secret = credentials["app_secret"]

    if not app_id or not app_secret:
        return None, "飞书 App ID 或 App Secret 未配置，请在飞书插件配置页中完成配置。"

    cache_key = f"{TENANT_TOKEN_CACHE_PREFIX}{app_id}"
    if not force_refresh:
        cached = cache.get(cache_key)
        if cached:
            return str(cached), None

    response = requests.post(
        f"{FEISHU_BASE_URL}/auth/v3/tenant_access_token/internal",
        json={"app_id": app_id, "app_secret": app_secret},
        timeout=10,
    )
    data = response.json()
    if data.get("code") != 0:
        return None, f"获取飞书 Token 失败: {data.get('msg') or response.text[:200]}"

    token = str(data.get("tenant_access_token") or "").strip()
    if not token:
        return None, "飞书返回空的 tenant_access_token。"

    expire = int(data.get("expire") or TENANT_TOKEN_TTL_SECONDS)
    cache.set(cache_key, token, timeout=max(60, min(expire - 300, TENANT_TOKEN_TTL_SECONDS)))
    return token, None


def require_tenant_access_token() -> str:
    token, error = get_tenant_access_token()
    if error or not token:
        raise FeishuApiError(error or "无法获取飞书访问令牌。")
    return token


def generate_qrcode_png_bytes(content: str) -> bytes:
    import segno

    qr = segno.make(content, error="m")
    buffer = io.BytesIO()
    qr.save(buffer, kind="png", scale=8, border=2)
    return buffer.getvalue()


def upload_image(image_bytes: bytes, image_type: str = "message", access_token: str | None = None) -> str:
    token = access_token or require_tenant_access_token()
    response = requests.post(
        f"{FEISHU_BASE_URL}/im/v1/images",
        headers={"Authorization": f"Bearer {token}"},
        data={"image_type": image_type},
        files={"image": ("qrcode.png", image_bytes, "image/png")},
        timeout=15,
    )
    data = response.json()
    if response.status_code != 200 or data.get("code") != 0:
        raise FeishuApiError(f"上传飞书图片失败: {data.get('msg') or response.text[:200]}")
    image_key = str((data.get("data") or {}).get("image_key") or "").strip()
    if not image_key:
        raise FeishuApiError("飞书图片上传成功但未返回 image_key。")
    return image_key


def build_markdown_card(
    title: str,
    content: str,
    template: str = "blue",
    image_key: str = "",
    alt_text: str = "",
    custom_width: int | None = None,
) -> dict:
    elements = []
    if content:
        elements.append({"tag": "markdown", "content": content})
    if image_key:
        image_element = {
            "tag": "img",
            "img_key": image_key,
            "alt": {"tag": "plain_text", "content": alt_text or "二维码"},
        }
        if custom_width is not None:
            image_element["custom_width"] = max(278, min(580, int(custom_width)))
        elements.append(image_element)
    return {
        "config": {"wide_screen_mode": True},
        "header": {
            "title": {"tag": "plain_text", "content": title},
            "template": template or "blue",
        },
        "elements": elements,
    }


def send_interactive_card(
    receive_id_type: str,
    receive_id: str,
    card: dict,
    uuid_key: str | None = None,
    access_token: str | None = None,
) -> dict:
    token = access_token or require_tenant_access_token()
    payload = {
        "receive_id": receive_id,
        "msg_type": "interactive",
        "content": json.dumps(card, ensure_ascii=False),
    }
    if uuid_key:
        payload["uuid"] = uuid_key

    response = requests.post(
        f"{FEISHU_BASE_URL}/im/v1/messages",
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
            f"发送飞书消息失败（{receive_id_type}={receive_id}）: {data.get('msg') or response.text[:200]}"
        )
    return data.get("data") if isinstance(data.get("data"), dict) else {}


def update_card_message(message_id: str, card: dict, access_token: str | None = None) -> None:
    token = access_token or require_tenant_access_token()
    response = requests.patch(
        f"{FEISHU_BASE_URL}/im/v1/messages/{message_id}",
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
        result.append({"open_id": open_id, "name": name})
    return result


def _is_no_dept_authority(code, message):
    text = f"{code} {message}".lower()
    keywords = ("no dept authority", "no department authority", "无部门权限", "部门权限")
    return any(keyword in text for keyword in keywords)


def _fetch_users_by_department(headers, department_id, department_id_type=None):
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
            f"{FEISHU_BASE_URL}/contact/v3/users/find_by_department",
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


def _fetch_contact_scopes(headers):
    response = requests.get(
        f"{FEISHU_BASE_URL}/contact/v3/scopes",
        headers=headers,
        timeout=10,
    )
    data = response.json()
    if data.get("code") != 0:
        return None, data
    return data.get("data", {}) or {}, None


def _fetch_visible_department_roots(headers):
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
            f"{FEISHU_BASE_URL}/contact/v3/departments",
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
            open_dep_id = str(item.get("open_department_id") or "").strip()
            if not open_dep_id:
                continue
            parent_open_dep_id = str(item.get("open_parent_department_id") or "").strip()
            if not parent_open_dep_id and isinstance(item.get("parent_department_ids"), list):
                for parent_id in item["parent_department_ids"]:
                    parent_str = str(parent_id).strip()
                    if parent_str.startswith("od-"):
                        parent_open_dep_id = parent_str
                        break
            departments.append(
                {
                    "open_department_id": open_dep_id,
                    "open_parent_department_id": parent_open_dep_id,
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


def fetch_visible_feishu_users() -> dict:
    token, error = get_tenant_access_token()
    if error:
        return {"users": [], "error": error}

    headers = {"Authorization": f"Bearer {token}"}
    all_users, fetch_error = _fetch_users_by_department(headers, department_id="0")
    if not fetch_error:
        return {"users": _normalize_users(all_users)}

    code = fetch_error.get("code")
    message = fetch_error.get("msg", "未知错误")
    if str(code) == "99991672":
        return {
            "users": [],
            "error": "飞书应用缺少通讯录权限",
            "hint": "请在飞书开放平台开通 contact:contact.base:readonly 权限，并发布新版本",
        }

    if _is_no_dept_authority(code, message):
        scope_data, scope_error = _fetch_contact_scopes(headers)
        if scope_error:
            return {
                "users": [],
                "error": "无法获取飞书通讯录授权范围",
                "hint": f"请检查飞书应用可见范围与通讯录权限后重试（{scope_error.get('msg', '')}）",
            }
        roots, roots_error = _fetch_visible_department_roots(headers)
        root_seeds = [(dep_id, "open_department_id") for dep_id in roots] if not roots_error else []
        scope_seeds = root_seeds or _list_scope_seed_departments(scope_data)
        if scope_seeds:
            merged_users = []
            fetch_errors = []
            for dep_id, dep_type in scope_seeds:
                scoped_users, scoped_error = _fetch_users_by_department(
                    headers=headers,
                    department_id=dep_id,
                    department_id_type=dep_type,
                )
                if scoped_error:
                    fetch_errors.append(f"{dep_type}:{dep_id}:{scoped_error.get('msg')}")
                    continue
                merged_users.extend(scoped_users or [])
            merged_users = _normalize_users(merged_users)
            if merged_users:
                return {"users": merged_users}
            if fetch_errors:
                return {
                    "users": [],
                    "error": "飞书用户递归拉取失败",
                    "hint": f"seeds={len(scope_seeds)}; " + "; ".join(fetch_errors[:3]),
                }
        users = _extract_scope_users(scope_data)
        if users:
            return {"users": users}
        return {
            "users": [],
            "error": "当前飞书应用可访问范围内没有可用用户",
            "hint": "请检查飞书应用可见范围是否包含目标部门/成员，并确认已发布新版本",
        }

    return {"users": [], "error": message}
