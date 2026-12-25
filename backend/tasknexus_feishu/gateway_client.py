import hmac
import logging

import requests

from plugin_system.sdk.managed_services import (
    ManagedServiceEndpoint,
    get_managed_service_endpoint,
)

from .config_schema import (
    CALLBACK_MODE_LONG_CONNECTION,
    PLUGIN_ID,
    get_feishu_config_version,
    get_feishu_runtime_credentials,
    list_long_connection_app_targets,
)

logger = logging.getLogger("django")

GATEWAY_SERVICE_NAME = "gateway"
GATEWAY_TIMEOUT_SECONDS = 3


def get_gateway_endpoint() -> ManagedServiceEndpoint | None:
    return get_managed_service_endpoint(PLUGIN_ID, GATEWAY_SERVICE_NAME)


def verify_gateway_bearer_token(request) -> bool:
    endpoint = get_gateway_endpoint()
    if endpoint is None or not endpoint.token:
        return False
    auth_header = str(request.headers.get("Authorization") or "").strip()
    if not auth_header.startswith("Bearer "):
        return False
    candidate = auth_header[len("Bearer "):].strip()
    return hmac.compare_digest(candidate, endpoint.token)


def build_gateway_apps_payload() -> dict:
    targets = list_long_connection_app_targets()
    global_credentials = get_feishu_runtime_credentials()
    idle_reason = ""
    if not targets:
        callback_mode = global_credentials.get("callback_mode", CALLBACK_MODE_LONG_CONNECTION)
        idle_reason = (
            "当前使用 HTTP 回调模式"
            if callback_mode != CALLBACK_MODE_LONG_CONNECTION
            else "未配置飞书 App ID 或 App Secret"
        )
    return {
        "config_version": get_feishu_config_version(),
        "primary_app_id": global_credentials.get("app_id", ""),
        "idle_reason": idle_reason,
        "apps": [
            {
                "app_id": item["app_id"],
                "app_secret": item["app_secret"],
                "domain": item["domain"],
                "ws_domain": item["endpoints"]["ws_domain"],
                "source": item["source"],
                "project_id": item["project_id"],
            }
            for item in targets
        ],
    }


def push_apps_to_gateway() -> dict:
    endpoint = get_gateway_endpoint()
    if endpoint is None:
        return {"synced": 0, "skipped": True}
    headers = {"Content-Type": "application/json; charset=utf-8"}
    if endpoint.token:
        headers["Authorization"] = f"Bearer {endpoint.token}"
    try:
        response = requests.put(
            f"{endpoint.base_url}/internal/apps",
            headers=headers,
            json=build_gateway_apps_payload(),
            timeout=GATEWAY_TIMEOUT_SECONDS,
        )
        if not response.ok:
            logger.warning(
                "同步飞书长连接应用列表到托管网关失败（HTTP %s）：%s",
                response.status_code,
                response.text[:200],
            )
            return {"synced": 0, "error": f"HTTP {response.status_code}"}
        return response.json()
    except requests.RequestException as exc:
        logger.warning("同步飞书长连接应用列表到托管网关失败: %s", exc)
        return {"synced": 0, "error": str(exc)}


def _serialize_gateway_meta(endpoint: ManagedServiceEndpoint | None) -> dict:
    if endpoint is None:
        return {
            "available": False,
            "service_name": GATEWAY_SERVICE_NAME,
            "status": "UNAVAILABLE",
            "runtime_driver": "",
            "external_override_enabled": False,
            "endpoint_url": "",
        }
    return {
        "available": True,
        "service_name": endpoint.service_name,
        "status": endpoint.status,
        "runtime_driver": endpoint.runtime_driver,
        "external_override_enabled": endpoint.external_override_enabled,
        "endpoint_url": endpoint.base_url,
    }


def _normalize_app_status(raw: dict) -> dict:
    return {
        "connected": bool(raw.get("connected")),
        "status": str(raw.get("status") or "stopped"),
        "connected_at": raw.get("connected_at") or None,
        "last_heartbeat": raw.get("last_heartbeat") or None,
        "last_error": str(raw.get("last_error") or ""),
        "events_received": int(raw.get("events_received") or 0),
    }


def fetch_gateway_status(app_id: str = "") -> tuple[dict, dict]:
    endpoint = get_gateway_endpoint()
    gateway_meta = _serialize_gateway_meta(endpoint)
    if endpoint is None:
        return (
            {
                "connected": False,
                "status": "stopped",
                "connected_at": None,
                "last_heartbeat": None,
                "last_error": "飞书长连接托管网关尚未就绪，请在插件管理检查托管服务状态、配置外部覆写或切换为 HTTP 回调模式。",
            },
            gateway_meta,
        )

    headers = {"Accept": "application/json"}
    if endpoint.token:
        headers["Authorization"] = f"Bearer {endpoint.token}"

    try:
        response = requests.get(
            f"{endpoint.base_url}/internal/status",
            headers=headers,
            timeout=GATEWAY_TIMEOUT_SECONDS,
        )
        if not response.ok:
            return (
                {
                    "connected": False,
                    "status": "error",
                    "connected_at": None,
                    "last_heartbeat": None,
                    "last_error": f"查询托管网关状态失败（HTTP {response.status_code}）。",
                },
                gateway_meta,
            )
        data = response.json()
    except requests.RequestException as exc:
        return (
            {
                "connected": False,
                "status": "error",
                "connected_at": None,
                "last_heartbeat": None,
                "last_error": f"无法连接飞书长连接托管网关：{exc}",
            },
            gateway_meta,
        )

    apps = data.get("apps") if isinstance(data.get("apps"), dict) else {}
    if app_id and app_id in apps:
        return _normalize_app_status(apps[app_id]), gateway_meta

    primary_app_id = str(data.get("primary_app_id") or "")
    if not app_id and primary_app_id and primary_app_id in apps:
        return _normalize_app_status(apps[primary_app_id]), gateway_meta

    if not apps:
        return (
            {
                "connected": False,
                "status": "idle",
                "connected_at": None,
                "last_heartbeat": None,
                "last_error": str(data.get("idle_reason") or ""),
            },
            gateway_meta,
        )

    if app_id:
        return (
            {
                "connected": False,
                "status": "idle",
                "connected_at": None,
                "last_heartbeat": None,
                "last_error": "当前应用未启用长连接或尚未同步至托管网关。",
            },
            gateway_meta,
        )

    first_app = next(iter(apps.values()))
    return _normalize_app_status(first_app), gateway_meta
