import asyncio
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import logging
import threading

from django.db import close_old_connections
from time_utils.utils import now

from .approval_v4 import handle_approval_status_event
from .bot_events import (
    handle_bot_chat_membership_change,
    handle_bot_menu_event,
    handle_bot_p2p_entered_event,
    handle_im_message_event,
    handle_url_preview_event,
)
from .card_callback import dispatch_card_callback
from .config_schema import (
    CALLBACK_MODE_LONG_CONNECTION,
    get_feishu_config_version,
    get_feishu_runtime_credentials,
    list_long_connection_app_targets,
    set_feishu_ws_status,
)

logger = logging.getLogger("django")

POLL_INTERVAL_SECONDS = 5
HEARTBEAT_INTERVAL_SECONDS = 25
_EVENT_EXECUTOR = ThreadPoolExecutor(
    max_workers=8,
    thread_name_prefix="feishu-ws-event",
)


def _run_in_worker(function, *args, **kwargs):
    close_old_connections()
    try:
        return function(*args, **kwargs)
    finally:
        close_old_connections()


def _credentials_fingerprint(credentials: dict) -> str:
    raw = "|".join(
        [
            str(credentials.get("domain") or ""),
            str(credentials.get("callback_mode") or ""),
            str(credentials.get("app_id") or ""),
            str(credentials.get("app_secret") or ""),
        ]
    )
    return hashlib.sha256(raw.encode("utf-8")).hexdigest()


def _extract_card_action_payload(data) -> dict:
    event = getattr(data, "event", None)
    action = getattr(event, "action", None)
    operator = getattr(event, "operator", None)
    context = getattr(event, "context", None)

    raw_value = getattr(action, "value", None)
    raw_form_value = getattr(action, "form_value", None)
    raw_options = getattr(action, "options", None)
    return {
        "value": raw_value if isinstance(raw_value, dict) else {},
        "form_value": raw_form_value if isinstance(raw_form_value, dict) else {},
        "input_value": str(getattr(action, "input_value", "") or ""),
        "option": str(getattr(action, "option", "") or ""),
        "options": [str(item) for item in raw_options] if isinstance(raw_options, list) else [],
        "checked": getattr(action, "checked", None),
        "operator_open_id": str(getattr(operator, "open_id", "") or "").strip(),
        "message_id": str(getattr(context, "open_message_id", "") or "").strip(),
        "chat_id": str(getattr(context, "open_chat_id", "") or "").strip(),
    }


def dispatch_ws_card_event(data, credentials: dict | None = None):
    from lark_oapi.event.callback.model.p2_card_action_trigger import (
        CallBackCard,
        CallBackToast,
        P2CardActionTriggerResponse,
    )

    extracted = _extract_card_action_payload(data)
    result = _EVENT_EXECUTOR.submit(
        _run_in_worker,
        dispatch_card_callback,
        value=extracted["value"],
        operator_open_id=extracted["operator_open_id"],
        message_id=extracted["message_id"],
        form_value=extracted["form_value"],
        input_value=extracted["input_value"],
        option=extracted["option"],
        options=extracted["options"],
        checked=extracted["checked"],
        chat_id=extracted["chat_id"],
        credentials=credentials,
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


def dispatch_ws_url_preview_event(data, credentials: dict | None = None):
    from lark_oapi.event.callback.model.p2_url_preview_get import (
        CallBackCard,
        P2URLPreviewGetResponse,
        URLPreviewGetInline,
        URLPreviewGetInlineURL,
    )

    event = getattr(data, "event", None)
    operator = getattr(event, "operator", None)
    context = getattr(event, "context", None)
    url = str(getattr(context, "url", "") or "").strip()
    operator_open_id = str(getattr(operator, "open_id", "") or "").strip()

    result = _EVENT_EXECUTOR.submit(
        _run_in_worker,
        handle_url_preview_event,
        url=url,
        operator_open_id=operator_open_id,
        credentials=credentials,
    ).result()

    response = P2URLPreviewGetResponse({})
    if not isinstance(result, dict):
        return response
    inline_data = result.get("inline")
    if isinstance(inline_data, dict) and inline_data.get("title"):
        inline = URLPreviewGetInline()
        inline.title = str(inline_data["title"])
        if inline_data.get("url"):
            inline_url = URLPreviewGetInlineURL()
            inline_url.copy_url = str(inline_data["url"])
            inline.url = inline_url
        response.inline = inline
    card_data = result.get("card")
    if isinstance(card_data, dict) and card_data.get("data"):
        card = CallBackCard()
        card.type = str(card_data.get("type") or "raw")
        card.data = card_data["data"]
        response.card = card
    return response


def _dispatch_ws_im_message(data, credentials: dict) -> None:
    event = getattr(data, "event", None)
    sender = getattr(event, "sender", None)
    sender_id = getattr(sender, "sender_id", None)
    message = getattr(event, "message", None)
    payload = {
        "sender_open_id": str(getattr(sender_id, "open_id", "") or "").strip(),
        "sender_type": str(getattr(sender, "sender_type", "") or "").strip(),
        "message_id": str(getattr(message, "message_id", "") or "").strip(),
        "chat_id": str(getattr(message, "chat_id", "") or "").strip(),
        "chat_type": str(getattr(message, "chat_type", "") or "").strip(),
        "message_type": str(getattr(message, "message_type", "") or "").strip(),
        "content": str(getattr(message, "content", "") or ""),
    }
    _EVENT_EXECUTOR.submit(_run_in_worker, handle_im_message_event, payload, credentials)


def _dispatch_ws_bot_menu(data, credentials: dict) -> None:
    event = getattr(data, "event", None)
    operator = getattr(event, "operator", None)
    operator_id = getattr(operator, "operator_id", None)
    payload = {
        "event_key": str(getattr(event, "event_key", "") or "").strip(),
        "operator_open_id": str(getattr(operator_id, "open_id", "") or "").strip(),
    }
    _EVENT_EXECUTOR.submit(_run_in_worker, handle_bot_menu_event, payload, credentials)


def _dispatch_ws_p2p_entered(data, credentials: dict) -> None:
    event = getattr(data, "event", None)
    operator_id = getattr(event, "operator_id", None)
    payload = {
        "operator_open_id": str(getattr(operator_id, "open_id", "") or "").strip(),
        "chat_id": str(getattr(event, "chat_id", "") or "").strip(),
    }
    _EVENT_EXECUTOR.submit(_run_in_worker, handle_bot_p2p_entered_event, payload, credentials)


def _dispatch_ws_bot_chat_membership(data, credentials: dict) -> None:
    _EVENT_EXECUTOR.submit(_run_in_worker, handle_bot_chat_membership_change, credentials)


def _dispatch_ws_approval_event(data, credentials: dict) -> None:
    event = getattr(data, "event", None)
    if isinstance(event, dict):
        event_dict = event
    else:
        raw_object = getattr(event, "object", None)
        if isinstance(raw_object, dict):
            event_dict = raw_object
        else:
            try:
                event_dict = json.loads(json.dumps(event, default=lambda item: getattr(item, "__dict__", {})))
            except Exception:
                event_dict = {}
    _EVENT_EXECUTOR.submit(_run_in_worker, handle_approval_status_event, event_dict, credentials)


def _build_ws_client(credentials: dict):
    import lark_oapi as lark

    builder = (
        lark.EventDispatcherHandler.builder("", "")
        .register_p2_card_action_trigger(lambda data: dispatch_ws_card_event(data, credentials))
        .register_p2_url_preview_get(lambda data: dispatch_ws_url_preview_event(data, credentials))
        .register_p2_im_message_receive_v1(lambda data: _dispatch_ws_im_message(data, credentials))
        .register_p2_application_bot_menu_v6(lambda data: _dispatch_ws_bot_menu(data, credentials))
        .register_p2_im_chat_access_event_bot_p2p_chat_entered_v1(
            lambda data: _dispatch_ws_p2p_entered(data, credentials)
        )
        .register_p2_im_chat_member_bot_added_v1(
            lambda data: _dispatch_ws_bot_chat_membership(data, credentials)
        )
        .register_p2_im_chat_member_bot_deleted_v1(
            lambda data: _dispatch_ws_bot_chat_membership(data, credentials)
        )
        .register_p2_approval_approval_updated_v4(
            lambda data: _dispatch_ws_approval_event(data, credentials)
        )
        .register_p1_customized_event(
            "approval_instance",
            lambda data: _dispatch_ws_approval_event(data, credentials),
        )
        .register_p2_customized_event(
            "approval.instance.status_changed_v4",
            lambda data: _dispatch_ws_approval_event(data, credentials),
        )
    )
    event_handler = builder.build()
    ws_domain = str(
        (credentials.get("endpoints") or {}).get("ws_domain") or "https://open.feishu.cn"
    )
    return lark.ws.Client(
        credentials["app_id"],
        credentials["app_secret"],
        event_handler=event_handler,
        log_level=lark.LogLevel.INFO,
        domain=ws_domain,
    )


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


class _FeishuAppSession:
    def __init__(self, credentials: dict, is_primary: bool):
        self.credentials = credentials
        self.app_id = credentials["app_id"]
        self.fingerprint = _credentials_fingerprint(credentials)
        self.is_primary = is_primary
        self.stop_event = threading.Event()
        self.client = None
        self.thread = threading.Thread(
            target=self._run,
            name=f"feishu-ws-{self.app_id[:12]}",
            daemon=True,
        )

    def start(self) -> None:
        self.thread.start()

    def stop(self) -> None:
        self.stop_event.set()
        if self.client is not None:
            _stop_lark_ws_client(self.client)

    def _publish_status(self, payload: dict) -> None:
        set_feishu_ws_status(payload, app_id=self.app_id)
        if self.is_primary:
            set_feishu_ws_status(payload)

    def _run(self) -> None:
        while not self.stop_event.is_set():
            connected_at = now().isoformat()
            session_stop = threading.Event()
            try:
                self.client = _build_ws_client(self.credentials)

                def heartbeat():
                    while not self.stop_event.is_set() and not session_stop.is_set():
                        self._publish_status(
                            {
                                "connected": True,
                                "status": "connected",
                                "app_id": self.app_id,
                                "connected_at": connected_at,
                                "last_heartbeat": now().isoformat(),
                                "last_error": "",
                            }
                        )
                        if session_stop.wait(HEARTBEAT_INTERVAL_SECONDS):
                            return

                heartbeat_thread = threading.Thread(target=heartbeat, daemon=True)
                heartbeat_thread.start()

                loop = asyncio.new_event_loop()
                asyncio.set_event_loop(loop)
                try:
                    self.client.start()
                finally:
                    session_stop.set()
                    loop.close()
            except Exception as exc:
                logger.exception("飞书应用 %s 长连接运行异常: %s", self.app_id, exc)
                self._publish_status(
                    {
                        "connected": False,
                        "status": "error",
                        "app_id": self.app_id,
                        "connected_at": None,
                        "last_heartbeat": now().isoformat(),
                        "last_error": str(exc),
                    }
                )
                self.stop_event.wait(POLL_INTERVAL_SECONDS)

        self._publish_status(
            {
                "connected": False,
                "status": "stopped",
                "app_id": self.app_id,
                "connected_at": None,
                "last_heartbeat": now().isoformat(),
                "last_error": "",
            }
        )


def run_feishu_ws_listener(stop_event: threading.Event) -> None:
    active_sessions: dict[str, _FeishuAppSession] = {}
    last_config_version = ""

    try:
        while not stop_event.is_set():
            current_version = get_feishu_config_version()
            targets = list_long_connection_app_targets()
            global_credentials = get_feishu_runtime_credentials()
            global_app_id = global_credentials.get("app_id", "")

            if not targets:
                for session in list(active_sessions.values()):
                    session.stop()
                active_sessions.clear()
                callback_mode = global_credentials.get(
                    "callback_mode",
                    CALLBACK_MODE_LONG_CONNECTION,
                )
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

            desired_map = {item["app_id"]: item for item in targets}
            for app_id in list(active_sessions.keys()):
                existing = active_sessions[app_id]
                desired = desired_map.get(app_id)
                if desired is None or _credentials_fingerprint(desired) != existing.fingerprint:
                    logger.info("停止或重建飞书应用 %s 的长连接会话。", app_id)
                    existing.stop()
                    active_sessions.pop(app_id, None)

            for app_id, desired in desired_map.items():
                existing = active_sessions.get(app_id)
                if existing is not None and existing.thread.is_alive():
                    continue
                is_primary = bool(global_app_id and app_id == global_app_id) or len(desired_map) == 1
                session = _FeishuAppSession(desired, is_primary=is_primary)
                active_sessions[app_id] = session
                session.start()

            if current_version != last_config_version:
                last_config_version = current_version
            stop_event.wait(POLL_INTERVAL_SECONDS)
    finally:
        for session in list(active_sessions.values()):
            session.stop()
        set_feishu_ws_status(
            {
                "connected": False,
                "status": "stopped",
                "connected_at": None,
                "last_heartbeat": now().isoformat(),
                "last_error": "",
            }
        )
