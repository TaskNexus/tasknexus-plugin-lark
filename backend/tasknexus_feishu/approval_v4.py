import json
import logging

from django.core.cache import cache
import requests

from .config_schema import resolve_effective_feishu_credentials, resolve_feishu_endpoints
from .feishu_api import FeishuApiError, require_tenant_access_token
from .ws_bridge import forward_approval_event_to_ws_subscribers

logger = logging.getLogger("django")

APPROVAL_STATUS_CACHE_PREFIX = "tasknexus:feishu:approval_status:"
APPROVAL_STATUS_CACHE_TTL_SECONDS = 86400
UNSUPPORTED_FORM_WIDGET_TYPES = {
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
}


def _resolve_approval_base_url(project=None, credentials: dict | None = None) -> tuple[dict, str]:
    resolved = credentials if isinstance(credentials, dict) else resolve_effective_feishu_credentials(project)
    endpoints = resolved.get("endpoints") or resolve_feishu_endpoints(resolved.get("domain", "feishu"))
    return resolved, endpoints["open_base_url"]


def get_approval_definition(
    approval_code: str,
    *,
    project=None,
    credentials: dict | None = None,
) -> dict:
    normalized_code = str(approval_code or "").strip()
    if not normalized_code:
        raise FeishuApiError("审批定义 approval_code 不能为空。")
    resolved, base_url = _resolve_approval_base_url(project=project, credentials=credentials)
    token = require_tenant_access_token(credentials=resolved)
    response = requests.get(
        f"{base_url}/approval/v4/approvals/{normalized_code}",
        params={"locale": "zh-CN", "with_admin_id": "false"},
        headers={"Authorization": f"Bearer {token}"},
        timeout=10,
    )
    data = response.json()
    if response.status_code != 200 or data.get("code") != 0:
        raise FeishuApiError(
            f"获取飞书审批定义失败（需开通 approval:approval:readonly 权限）："
            f"{data.get('msg') or response.text[:200]}"
        )
    detail = data.get("data") if isinstance(data.get("data"), dict) else {}
    raw_form = detail.get("form")
    parsed_form = []
    if isinstance(raw_form, str) and raw_form.strip():
        try:
            loaded = json.loads(raw_form)
            if isinstance(loaded, list):
                parsed_form = loaded
        except json.JSONDecodeError:
            parsed_form = []
    elif isinstance(raw_form, list):
        parsed_form = raw_form

    unsupported_types = sorted(
        {
            str(widget.get("type") or "")
            for widget in parsed_form
            if isinstance(widget, dict) and str(widget.get("type") or "") in UNSUPPORTED_FORM_WIDGET_TYPES
        }
    )
    return {
        "approval_code": normalized_code,
        "approval_name": str(detail.get("approval_name") or "").strip(),
        "status": str(detail.get("status") or "").strip(),
        "form": parsed_form,
        "node_list": detail.get("node_list") if isinstance(detail.get("node_list"), list) else [],
        "unsupported_widget_types": unsupported_types,
    }


def subscribe_approval_definition(
    approval_code: str,
    *,
    project=None,
    credentials: dict | None = None,
) -> bool:
    normalized_code = str(approval_code or "").strip()
    if not normalized_code:
        return False
    resolved, base_url = _resolve_approval_base_url(project=project, credentials=credentials)
    token = require_tenant_access_token(credentials=resolved)
    response = requests.post(
        f"{base_url}/approval/v4/approvals/{normalized_code}/subscribe",
        headers={"Authorization": f"Bearer {token}"},
        timeout=10,
    )
    data = response.json()
    code = data.get("code")
    if response.status_code == 200 and code in (0, 1390007):
        return True
    logger.warning(
        "订阅飞书审批事件失败 approval_code=%s: %s",
        normalized_code,
        data.get("msg") or response.text[:200],
    )
    return False


def create_approval_instance(
    *,
    approval_code: str,
    open_id: str,
    form: list | str = "",
    node_approver_open_id_list: list[dict] | None = None,
    uuid_key: str = "",
    auto_subscribe: bool = True,
    project=None,
    credentials: dict | None = None,
) -> dict:
    normalized_code = str(approval_code or "").strip()
    normalized_open_id = str(open_id or "").strip()
    if not normalized_code:
        raise FeishuApiError("审批定义 approval_code 不能为空。")
    if not normalized_open_id:
        raise FeishuApiError("审批发起人 open_id 不能为空。")

    resolved, base_url = _resolve_approval_base_url(project=project, credentials=credentials)
    if auto_subscribe:
        subscribe_approval_definition(normalized_code, credentials=resolved)

    token = require_tenant_access_token(credentials=resolved)
    if isinstance(form, list):
        serialized_form = json.dumps(form, ensure_ascii=False)
    else:
        serialized_form = str(form or "[]").strip() or "[]"

    payload: dict = {
        "approval_code": normalized_code,
        "open_id": normalized_open_id,
        "form": serialized_form,
    }
    if node_approver_open_id_list:
        payload["node_approver_open_id_list"] = node_approver_open_id_list
    if uuid_key:
        payload["uuid"] = uuid_key

    response = requests.post(
        f"{base_url}/approval/v4/instances",
        headers={
            "Authorization": f"Bearer {token}",
            "Content-Type": "application/json; charset=utf-8",
        },
        json=payload,
        timeout=15,
    )
    data = response.json()
    if response.status_code != 200 or data.get("code") != 0:
        raise FeishuApiError(
            f"创建飞书原生审批实例失败（需开通 approval:approval 权限）："
            f"{data.get('msg') or response.text[:200]}"
        )
    instance_code = str((data.get("data") or {}).get("instance_code") or "").strip()
    return {
        "approval_code": normalized_code,
        "instance_code": instance_code,
    }


def get_approval_instance(
    instance_code: str,
    *,
    project=None,
    credentials: dict | None = None,
) -> dict:
    normalized_instance = str(instance_code or "").strip()
    if not normalized_instance:
        raise FeishuApiError("审批实例 instance_code 不能为空。")
    resolved, base_url = _resolve_approval_base_url(project=project, credentials=credentials)
    token = require_tenant_access_token(credentials=resolved)
    response = requests.get(
        f"{base_url}/approval/v4/instances/{normalized_instance}",
        params={"locale": "zh-CN", "user_id_type": "open_id"},
        headers={"Authorization": f"Bearer {token}"},
        timeout=10,
    )
    data = response.json()
    if response.status_code != 200 or data.get("code") != 0:
        raise FeishuApiError(
            f"查询飞书审批实例失败：{data.get('msg') or response.text[:200]}"
        )
    detail = data.get("data") if isinstance(data.get("data"), dict) else {}
    return {
        "instance_code": normalized_instance,
        "approval_code": str(detail.get("approval_code") or "").strip(),
        "approval_name": str(detail.get("approval_name") or "").strip(),
        "status": str(detail.get("status") or "").strip(),
        "open_id": str(detail.get("open_id") or "").strip(),
        "start_time": detail.get("start_time"),
        "end_time": detail.get("end_time"),
        "timeline": detail.get("timeline") if isinstance(detail.get("timeline"), list) else [],
        "task_list": detail.get("task_list") if isinstance(detail.get("task_list"), list) else [],
    }


def cancel_approval_instance(
    approval_code: str,
    instance_code: str,
    open_id: str,
    *,
    project=None,
    credentials: dict | None = None,
) -> bool:
    resolved, base_url = _resolve_approval_base_url(project=project, credentials=credentials)
    token = require_tenant_access_token(credentials=resolved)
    response = requests.post(
        f"{base_url}/approval/v4/instances/cancel",
        params={"user_id_type": "open_id"},
        headers={
            "Authorization": f"Bearer {token}",
            "Content-Type": "application/json; charset=utf-8",
        },
        json={
            "approval_code": str(approval_code or "").strip(),
            "instance_code": str(instance_code or "").strip(),
            "user_id": str(open_id or "").strip(),
        },
        timeout=10,
    )
    data = response.json()
    if response.status_code != 200 or data.get("code") != 0:
        raise FeishuApiError(
            f"撤回飞书审批实例失败：{data.get('msg') or response.text[:200]}"
        )
    return True


def handle_approval_status_event(event_payload: dict, credentials: dict | None = None) -> dict:
    if not isinstance(event_payload, dict):
        return {}
    instance_code = str(
        event_payload.get("instance_code")
        or (event_payload.get("object") or {}).get("instance_code")
        or ""
    ).strip()
    status_value = str(
        event_payload.get("status")
        or (event_payload.get("object") or {}).get("status")
        or ""
    ).strip().upper()
    approval_code = str(
        event_payload.get("approval_code")
        or (event_payload.get("object") or {}).get("approval_code")
        or ""
    ).strip()
    if not instance_code:
        return {}

    record = {
        "type": "approval_instance",
        "approval_code": approval_code,
        "instance_code": instance_code,
        "status": status_value,
        "operate_time": event_payload.get("operate_time") or "",
    }
    cache.set(
        f"{APPROVAL_STATUS_CACHE_PREFIX}{instance_code}",
        record,
        timeout=APPROVAL_STATUS_CACHE_TTL_SECONDS,
    )
    forward_approval_event_to_ws_subscribers(instance_code, record)
    return record


def get_cached_approval_status(instance_code: str) -> dict | None:
    cached = cache.get(f"{APPROVAL_STATUS_CACHE_PREFIX}{str(instance_code or '').strip()}")
    return cached if isinstance(cached, dict) else None
