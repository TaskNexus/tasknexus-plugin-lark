from datetime import timedelta
import json
import logging

from django.db import transaction
from time_utils.utils import now

from .feishu_api import send_interactive_card, update_card_message
from .models import FeishuApprovalSession

logger = logging.getLogger("django")

DEFAULT_APPROVAL_TIMEOUT = 3600


def parse_open_ids(raw_value) -> list[str]:
    if isinstance(raw_value, list):
        candidates = [str(item).strip() for item in raw_value if str(item).strip()]
    else:
        text = str(raw_value or "").strip()
        if not text:
            return []
        try:
            parsed = json.loads(text)
        except json.JSONDecodeError:
            parsed = text
        if isinstance(parsed, list):
            candidates = [str(item).strip() for item in parsed if str(item).strip()]
        else:
            candidates = [
                item.strip()
                for item in str(parsed).replace("\n", ",").split(",")
                if item.strip()
            ]
    return list(dict.fromkeys(candidates))


def build_mentions(open_ids: list[str]) -> str:
    return " ".join(f"<at id={open_id}></at>" for open_id in open_ids)


def build_approval_card(
    *,
    title: str,
    content: str,
    approval_id: str,
    action_type: str,
    extra_value: dict | None = None,
) -> dict:
    base_value = {
        "approval_id": approval_id,
        "action_type": action_type,
        **(extra_value or {}),
    }
    return {
        "schema": "2.0",
        "config": {"update_multi": True},
        "header": {
            "title": {"tag": "plain_text", "content": title},
            "template": "orange",
        },
        "body": {
            "elements": [
                {"tag": "markdown", "content": content},
                {"tag": "hr"},
                {
                    "tag": "button",
                    "text": {"tag": "plain_text", "content": "通过"},
                    "type": "primary",
                    "behaviors": [
                        {
                            "type": "callback",
                            "value": {**base_value, "decision": "1"},
                        }
                    ],
                },
                {
                    "tag": "button",
                    "text": {"tag": "plain_text", "content": "拒绝"},
                    "type": "danger",
                    "behaviors": [
                        {
                            "type": "callback",
                            "value": {**base_value, "decision": "0"},
                        }
                    ],
                },
            ]
        },
    }


def build_result_card(
    *,
    title: str,
    content: str,
    approved: bool,
    operator_open_id: str = "",
) -> dict:
    status_text = "✅ 已通过" if approved else "❌ 已拒绝"
    template = "green" if approved else "red"
    lines = [f"**审批结果：{status_text}**"]
    if operator_open_id:
        role_label = "审批人" if approved else "拒绝人"
        lines.append(f"**{role_label}：<at id={operator_open_id}></at>**")
    return {
        "schema": "2.0",
        "config": {"update_multi": True},
        "header": {
            "title": {"tag": "plain_text", "content": title},
            "template": template,
        },
        "body": {
            "elements": [
                {"tag": "markdown", "content": content},
                {"tag": "hr"},
                {"tag": "markdown", "content": "\n".join(lines)},
            ]
        },
    }


def build_timeout_card(*, title: str, content: str) -> dict:
    return {
        "schema": "2.0",
        "config": {"update_multi": True},
        "header": {
            "title": {"tag": "plain_text", "content": title},
            "template": "grey",
        },
        "body": {
            "elements": [
                {"tag": "markdown", "content": content},
                {"tag": "hr"},
                {"tag": "markdown", "content": "**审批结果：⏱ 已超时**"},
            ]
        },
    }


def _invoke_bamboo_callback(node_id: str, node_version: str, payload: dict) -> tuple[bool, str]:
    from bamboo_engine import api as bamboo_api
    from pipeline.eri.runtime import BambooDjangoRuntime

    runtime = BambooDjangoRuntime()
    resolved_version = str(node_version or "").strip()
    if not resolved_version:
        state = runtime.get_state(node_id)
        resolved_version = str(getattr(state, "version", "") or "").strip()

    result = bamboo_api.callback(
        runtime=runtime,
        node_id=node_id,
        version=resolved_version,
        data=payload,
    )
    if result.result:
        return True, ""
    return False, str(result.message or "流程节点回调失败。")


def _schedule_timeout_task(session_id: str, timeout_seconds: int) -> None:
    from .tasks import expire_feishu_approval

    expire_feishu_approval.apply_async(args=[session_id], countdown=max(1, int(timeout_seconds)))


def create_group_approval_session(
    *,
    pipeline_id: str,
    node_id: str,
    node_version: str,
    chat_id: str,
    approver_open_ids: list[str],
    title: str,
    content: str,
    timeout_seconds: int = DEFAULT_APPROVAL_TIMEOUT,
) -> FeishuApprovalSession:
    mentions = build_mentions(approver_open_ids)
    rendered_content = f"{content}\n\n审批人：{mentions}" if mentions else content
    session = FeishuApprovalSession.objects.create(
        approval_type=FeishuApprovalSession.ApprovalTypes.GROUP,
        approval_mode=FeishuApprovalSession.ApprovalModes.ANY,
        pipeline_id=pipeline_id,
        node_id=node_id,
        node_version=node_version,
        chat_id=chat_id,
        title=title,
        content=rendered_content,
        approver_open_ids=approver_open_ids,
        expires_at=now() + timedelta(seconds=timeout_seconds),
    )
    card = build_approval_card(
        title=title,
        content=rendered_content,
        approval_id=str(session.id),
        action_type="feishu_group_approval",
        extra_value={"chat_id": chat_id},
    )
    response_data = send_interactive_card("chat_id", chat_id, card)
    message_id = str(response_data.get("message_id") or "").strip()
    session.message_ids = {"chat": message_id}
    session.save(update_fields=["message_ids", "updated_at"])
    _schedule_timeout_task(str(session.id), timeout_seconds)
    return session


def create_private_approval_session(
    *,
    pipeline_id: str,
    node_id: str,
    node_version: str,
    approver_open_ids: list[str],
    title: str,
    content: str,
    approval_mode: str = FeishuApprovalSession.ApprovalModes.ALL,
    timeout_seconds: int = DEFAULT_APPROVAL_TIMEOUT,
) -> FeishuApprovalSession:
    session = FeishuApprovalSession.objects.create(
        approval_type=FeishuApprovalSession.ApprovalTypes.PRIVATE,
        approval_mode=approval_mode,
        pipeline_id=pipeline_id,
        node_id=node_id,
        node_version=node_version,
        title=title,
        content=content,
        approver_open_ids=approver_open_ids,
        expires_at=now() + timedelta(seconds=timeout_seconds),
    )
    message_ids: dict[str, str] = {}
    for open_id in approver_open_ids:
        card = build_approval_card(
            title=title,
            content=content,
            approval_id=str(session.id),
            action_type="feishu_private_approval",
            extra_value={"open_id": open_id},
        )
        response_data = send_interactive_card("open_id", open_id, card)
        message_id = str(response_data.get("message_id") or "").strip()
        if message_id:
            message_ids[open_id] = message_id

    session.message_ids = message_ids
    session.save(update_fields=["message_ids", "updated_at"])
    _schedule_timeout_task(str(session.id), timeout_seconds)
    return session


def handle_card_action(
    *,
    value: dict,
    operator_open_id: str,
    message_id: str = "",
) -> dict:
    approval_id = str(value.get("approval_id") or "").strip()
    if approval_id:
        return _handle_session_approval_action(
            approval_id=approval_id,
            decision=str(value.get("decision") or "").strip(),
            operator_open_id=operator_open_id,
        )

    node_id = str(value.get("node_id") or "").strip()
    node_version = str(value.get("node_version") or "").strip()
    if not node_id or not node_version:
        return {"toast": {"type": "error", "content": "回调缺少 approval_id 或 node_id。"}}

    callback_payload = dict(value)
    callback_payload["clicker_open_id"] = operator_open_id
    callback_payload["message_id"] = message_id
    ok, error = _invoke_bamboo_callback(node_id, node_version, callback_payload)
    if not ok:
        logger.error("飞书卡片直接回调节点失败 node=%s err=%s", node_id, error)
        return {"toast": {"type": "error", "content": "交互已接收，但流程回调失败。"}}
    return {"toast": {"type": "success", "content": "已接收您的操作"}}


def _handle_session_approval_action(
    *,
    approval_id: str,
    decision: str,
    operator_open_id: str,
) -> dict:
    callback_info = None
    result_card = None

    with transaction.atomic():
        session = (
            FeishuApprovalSession.objects.select_for_update()
            .filter(id=approval_id)
            .first()
        )
        if session is None:
            return {"toast": {"type": "error", "content": "未找到对应的审批会话。"}}

        if session.status != FeishuApprovalSession.Statuses.PENDING:
            return {"toast": {"type": "info", "content": "该审批已结束，无需重复操作。"}}

        approver_set = set(session.approver_open_ids or [])
        if approver_set and operator_open_id not in approver_set:
            return {"toast": {"type": "warning", "content": "您不在本次审批人列表中。"}}

        decisions = dict(session.decisions or {})
        if operator_open_id in decisions:
            return {"toast": {"type": "info", "content": "您已完成本次审批。"}}

        approved_vote = decision == "1"
        decisions[operator_open_id] = "1" if approved_vote else "0"
        session.decisions = decisions

        result_card = build_result_card(
            title=session.title,
            content=session.content,
            approved=approved_vote,
            operator_open_id=operator_open_id,
        )

        is_resolved = False
        final_approved = False
        if session.approval_mode == FeishuApprovalSession.ApprovalModes.ANY:
            is_resolved = True
            final_approved = approved_vote
        else:
            if not approved_vote:
                is_resolved = True
                final_approved = False
            elif approver_set and approver_set.issubset(set(decisions.keys())):
                is_resolved = True
                final_approved = all(decisions[open_id] == "1" for open_id in approver_set)

        if is_resolved:
            session.status = (
                FeishuApprovalSession.Statuses.APPROVED
                if final_approved
                else FeishuApprovalSession.Statuses.REJECTED
            )
            session.resolved_by = operator_open_id
            session.resolved_at = now()
            callback_info = (
                session.node_id,
                session.node_version,
                {
                    "approval_id": str(session.id),
                    "approved": "1" if final_approved else "0",
                    "decision": "approve" if final_approved else "reject",
                    "approver_open_id": operator_open_id,
                    "decisions": decisions,
                },
            )

        session.save(
            update_fields=["decisions", "status", "resolved_by", "resolved_at", "updated_at"]
        )

    if callback_info is not None:
        node_id, node_version, callback_payload = callback_info
        ok, error = _invoke_bamboo_callback(node_id, node_version, callback_payload)
        if not ok:
            logger.error("飞书审批回调唤醒节点失败 node=%s err=%s", node_id, error)

    return {
        "toast": {
            "type": "success",
            "content": "已通过审批" if decision == "1" else "已拒绝审批",
        },
        "card": {
            "type": "raw",
            "data": result_card,
        },
    }


def expire_approval_session(session_id: str) -> bool:
    callback_info = None
    cards_to_update: list[tuple[str, dict]] = []

    with transaction.atomic():
        session = (
            FeishuApprovalSession.objects.select_for_update()
            .filter(id=session_id)
            .first()
        )
        if session is None or session.status != FeishuApprovalSession.Statuses.PENDING:
            return False

        session.status = FeishuApprovalSession.Statuses.TIMED_OUT
        session.resolved_at = now()
        session.save(update_fields=["status", "resolved_at", "updated_at"])

        timeout_card = build_timeout_card(title=session.title, content=session.content)
        for message_id in (session.message_ids or {}).values():
            if message_id:
                cards_to_update.append((str(message_id), timeout_card))

        callback_info = (
            session.node_id,
            session.node_version,
            {
                "approval_id": str(session.id),
                "approved": "0",
                "decision": "timeout",
                "approver_open_id": "",
                "decisions": dict(session.decisions or {}),
            },
        )

    for message_id, card in cards_to_update:
        try:
            update_card_message(message_id, card)
        except Exception as exc:
            logger.warning("审批超时更新卡片失败 message_id=%s: %s", message_id, exc)

    if callback_info is not None:
        node_id, node_version, callback_payload = callback_info
        ok, error = _invoke_bamboo_callback(node_id, node_version, callback_payload)
        if not ok:
            logger.error("飞书审批超时回调节点失败 node=%s err=%s", node_id, error)

    return True
