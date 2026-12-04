import asyncio
from concurrent.futures import ThreadPoolExecutor
import hashlib
import logging
import threading

from django.db import close_old_connections
from time_utils.utils import now

from .card_callback import dispatch_card_callback
from .config_schema import (
    CALLBACK_MODE_LONG_CONNECTION,
    get_feishu_config_version,
    get_feishu_runtime_credentials,
    set_feishu_ws_status,
)

logger = logging.getLogger("django")

POLL_INTERVAL_SECONDS = 5
HEARTBEAT_INTERVAL_SECONDS = 25
_CARD_CALLBACK_EXECUTOR = ThreadPoolExecutor(
    max_workers=4,
    thread_name_prefix="feishu-card-callback",
)


def _run_card_callback_in_worker(
    value: dict,
    operator_open_id: str,
    message_id: str,
) -> dict:
    close_old_connections()
    try:
        return dispatch_card_callback(
            value=value,
            operator_open_id=operator_open_id,
            message_id=message_id,
        )
    finally:
        close_old_connections()


def _credentials_fingerprint(credentials: dict) -> str:
    raw = "|".join(
        [
            credentials.get("callback_mode", ""),
            credentials.get("app_id", ""),
            credentials.get("app_secret", ""),
        ]
    )
    return hashlib.sha256(raw.encode("utf-8")).hexdigest()


def _extract_card_action_payload(data) -> tuple[dict, str, str]:
    event = getattr(data, "event", None)
    action = getattr(event, "action", None)
    operator = getattr(event, "operator", None)
    context = getattr(event, "context", None)

    raw_value = getattr(action, "value", None)
    value = raw_value if isinstance(raw_value, dict) else {}
    operator_open_id = str(getattr(operator, "open_id", "") or "").strip()
    message_id = str(getattr(context, "open_message_id", "") or "").strip()
    return value, operator_open_id, message_id


def dispatch_ws_card_event(data):
    from lark_oapi.event.callback.model.p2_card_action_trigger import (
        CallBackCard,
        CallBackToast,
        P2CardActionTriggerResponse,
    )

    value, operator_open_id, message_id = _extract_card_action_payload(data)
    result = _CARD_CALLBACK_EXECUTOR.submit(
        _run_card_callback_in_worker,
        value,
        operator_open_id,
        message_id,
    ).result()
    response = P2CardActionTriggerResponse({})
    toast_data = result.get("toast")
    if isinstance(toast_data, dict):
        toast = CallBackToast()
        toast.type = str(toast_data.get("type") or "info")
        toast.content = str(toast_data.get("content") or "")
        response.toast = toast

    card_data = result.get("card")
    if isinstance(card_data, dict) and card_data.get("data"):
        card = CallBackCard()
        card.type = str(card_data.get("type") or "raw")
        card.data = card_data["data"]
        response.card = card

    return response


def _build_ws_client(app_id: str, app_secret: str):
    import lark_oapi as lark

    event_handler = (
        lark.EventDispatcherHandler.builder("", "")
        .register_p2_card_action_trigger(dispatch_ws_card_event)
        .build()
    )
    return lark.ws.Client(
        app_id,
        app_secret,
        event_handler=event_handler,
        log_level=lark.LogLevel.INFO,
    )


def _run_ws_client_session(
    app_id: str,
    app_secret: str,
    fingerprint: str,
    config_version: str,
    stop_event: threading.Event,
) -> None:
    session_stop = threading.Event()
    client = _build_ws_client(app_id, app_secret)
    connected_at = now().isoformat()

    def heartbeat_and_watch():
        while not stop_event.is_set() and not session_stop.is_set():
            set_feishu_ws_status(
                {
                    "connected": True,
                    "status": "connected",
                    "connected_at": connected_at,
                    "last_heartbeat": now().isoformat(),
                    "last_error": "",
                }
            )
            if session_stop.wait(HEARTBEAT_INTERVAL_SECONDS):
                return
            current_credentials = get_feishu_runtime_credentials()
            if (
                get_feishu_config_version() != config_version
                or _credentials_fingerprint(current_credentials) != fingerprint
            ):
                logger.info("检测到飞书插件配置已更新，准备重建长连接。")
                session_stop.set()
                _stop_lark_ws_client(client)
                return

    watcher = threading.Thread(target=heartbeat_and_watch, daemon=True)
    watcher.start()

    def stop_on_parent_signal():
        while not session_stop.is_set():
            if stop_event.wait(1.0):
                session_stop.set()
                _stop_lark_ws_client(client)
                return

    terminator = threading.Thread(target=stop_on_parent_signal, daemon=True)
    terminator.start()

    loop = asyncio.new_event_loop()
    asyncio.set_event_loop(loop)
    try:
        client.start()
    finally:
        session_stop.set()
        loop.close()


def _stop_lark_ws_client(client) -> None:
    try:
        disconnect = getattr(client, "_disconnect", None)
        loop = getattr(client, "_loop", None)
        if callable(disconnect) and loop is not None and not loop.is_closed():
            asyncio.run_coroutine_threadsafe(disconnect(), loop)
        if loop is not None and not loop.is_closed():
            loop.call_soon_threadsafe(loop.stop)
    except Exception as exc:
        logger.warning("关闭飞书长连接客户端时发生异常: %s", exc)


def run_feishu_ws_listener(stop_event: threading.Event) -> None:
    while not stop_event.is_set():
        credentials = get_feishu_runtime_credentials()
        callback_mode = credentials.get("callback_mode", CALLBACK_MODE_LONG_CONNECTION)
        app_id = credentials.get("app_id", "")
        app_secret = credentials.get("app_secret", "")

        if callback_mode != CALLBACK_MODE_LONG_CONNECTION or not app_id or not app_secret:
            reason = (
                "当前使用 HTTP 回调模式"
                if callback_mode != CALLBACK_MODE_LONG_CONNECTION
                else "未配置飞书 App ID 或 App Secret"
            )
            set_feishu_ws_status(
                {
                    "connected": False,
                    "status": "idle",
                    "connected_at": None,
                    "last_heartbeat": now().isoformat(),
                    "last_error": reason,
                }
            )
            stop_event.wait(POLL_INTERVAL_SECONDS)
            continue

        fingerprint = _credentials_fingerprint(credentials)
        config_version = get_feishu_config_version()
        try:
            _run_ws_client_session(app_id, app_secret, fingerprint, config_version, stop_event)
        except Exception as exc:
            logger.exception("飞书长连接运行异常: %s", exc)
            set_feishu_ws_status(
                {
                    "connected": False,
                    "status": "error",
                    "connected_at": None,
                    "last_heartbeat": now().isoformat(),
                    "last_error": str(exc),
                }
            )
            raise

    set_feishu_ws_status(
        {
            "connected": False,
            "status": "stopped",
            "connected_at": None,
            "last_heartbeat": now().isoformat(),
            "last_error": "",
        }
    )
