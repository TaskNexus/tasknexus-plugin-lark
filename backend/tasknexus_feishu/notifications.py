import json
import logging
import threading

from plugin_system.sdk.tasks import (
    build_manual_intervention_payload,
    build_task_notification_payload,
)
from users.models import ExternalUserIdentity

from .config_schema import PLUGIN_ID, get_feishu_runtime_credentials

logger = logging.getLogger("django")


def _collect_feishu_open_ids(task) -> list[str]:
    open_ids: list[str] = []
    seen: set[str] = set()

    if getattr(task, "notify_enabled", False) and getattr(task, "notify_user_ids", None):
        identities = ExternalUserIdentity.objects.filter(
            user_id__in=task.notify_user_ids,
            provider=PLUGIN_ID,
        ).exclude(external_id="")
        for identity in identities:
            open_id = str(identity.external_id or "").strip()
            if open_id and open_id not in seen:
                seen.add(open_id)
                open_ids.append(open_id)

    notify_channels = getattr(task, "notify_channels", None)
    if isinstance(notify_channels, dict):
        feishu_channel = notify_channels.get(PLUGIN_ID)
        if isinstance(feishu_channel, dict) and feishu_channel.get("enabled"):
            for raw_target in feishu_channel.get("targets") or []:
                open_id = str(raw_target or "").strip()
                if open_id and open_id not in seen:
                    seen.add(open_id)
                    open_ids.append(open_id)

    return open_ids


def _send_cards_via_lark_sdk(task_id: int, title: str, message: str, card_color: str, open_ids: list[str]) -> None:
    try:
        credentials = get_feishu_runtime_credentials()
        app_id = credentials["app_id"]
        app_secret = credentials["app_secret"]
        if not app_id or not app_secret:
            logger.error("无法发送飞书通知（任务 %s）: 飞书插件未配置应用凭证。", task_id)
            return

        import lark_oapi as lark
        from lark_oapi.api.im.v1 import CreateMessageRequest, CreateMessageRequestBody

        client = (
            lark.Client.builder()
            .app_id(app_id)
            .app_secret(app_secret)
            .log_level(lark.LogLevel.INFO)
            .build()
        )
        card = {
            "config": {"wide_screen_mode": True},
            "header": {
                "title": {"tag": "plain_text", "content": title},
                "template": card_color,
            },
            "elements": [{"tag": "markdown", "content": message}],
        }
        content = json.dumps(card, ensure_ascii=False)

        for open_id in open_ids:
            try:
                request = (
                    CreateMessageRequest.builder()
                    .receive_id_type("open_id")
                    .request_body(
                        CreateMessageRequestBody.builder()
                        .receive_id(open_id)
                        .msg_type("interactive")
                        .content(content)
                        .build()
                    )
                    .build()
                )
                response = client.im.v1.message.create(request)
                if response.success():
                    logger.info("已发送任务 %s 飞书通知至 %s", task_id, open_id)
                else:
                    logger.warning("发送任务 %s 飞书通知失败（%s）: %s", task_id, open_id, response.msg)
            except Exception as exc:
                logger.exception("发送任务 %s 飞书通知异常（%s）: %s", task_id, open_id, exc)
    except Exception as exc:
        logger.exception("任务 %s 飞书通知线程执行异常: %s", task_id, exc)


def dispatch_task_terminal_feishu_notification(task, final_status: str) -> None:
    open_ids = _collect_feishu_open_ids(task)
    if not open_ids:
        return
    payload = build_task_notification_payload(task, status=final_status)
    thread = threading.Thread(
        target=_send_cards_via_lark_sdk,
        args=(
            payload["task_id"],
            payload["title"],
            payload["message"],
            payload["card_color"],
            open_ids,
        ),
        daemon=True,
    )
    thread.start()


def dispatch_manual_intervention_feishu_notification(task, failed_node_id: str) -> None:
    open_ids = _collect_feishu_open_ids(task)
    if not open_ids:
        return
    payload = build_manual_intervention_payload(task, failed_node_id)
    thread = threading.Thread(
        target=_send_cards_via_lark_sdk,
        args=(
            payload["task_id"],
            payload["title"],
            payload["message"],
            payload["card_color"],
            open_ids,
        ),
        daemon=True,
    )
    thread.start()
