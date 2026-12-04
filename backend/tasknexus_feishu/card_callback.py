import logging

from .ws_bridge import forward_to_legacy_ws_client

logger = logging.getLogger("django")


def _callback_bamboo_node(
    node_id: str,
    node_version: str,
    payload: dict,
) -> tuple[bool, str]:
    try:
        from bamboo_engine import api as bamboo_api
        from pipeline.eri.runtime import BambooDjangoRuntime

        runtime = BambooDjangoRuntime()
        result = bamboo_api.callback(
            runtime=runtime,
            node_id=node_id,
            version=node_version,
            data=payload,
        )
        if result.result:
            return True, ""
        return False, result.message or "流程节点回调返回失败"
    except Exception as exc:
        return False, str(exc)


def dispatch_card_callback(
    *,
    value: dict,
    operator_open_id: str,
    message_id: str,
) -> dict:
    action_value = value if isinstance(value, dict) else {}
    client_id = str(action_value.get("client_id") or "").strip()
    node_id = str(action_value.get("node_id") or "").strip()
    node_version = str(action_value.get("node_version") or "").strip()

    if client_id and not node_id:
        forward_to_legacy_ws_client(
            client_id,
            {
                "type": "card_callback",
                "open_message_id": message_id,
                "action": {
                    "value": action_value,
                    "open_id": operator_open_id,
                },
            },
        )
        return {}

    if not node_id or not node_version:
        return {"toast": {"type": "error", "content": "回调缺少 client_id 或 node_id/node_version"}}

    callback_payload = dict(action_value)
    callback_payload["clicker_open_id"] = operator_open_id
    callback_payload["message_id"] = message_id

    ok, error_message = _callback_bamboo_node(
        node_id=node_id,
        node_version=node_version,
        payload=callback_payload,
    )
    if not ok:
        logger.error(
            "飞书卡片回调流程节点失败 node=%s version=%s error=%s",
            node_id,
            node_version,
            error_message,
        )
        return {"toast": {"type": "error", "content": "交互已接收，但流程回调失败"}}

    return {"toast": {"type": "success", "content": "已接收您的操作"}}
