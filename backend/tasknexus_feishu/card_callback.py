import logging

from rest_framework.exceptions import PermissionDenied

from config.permissions import check_project_permission
from plugin_system.sdk.tasks import (
    approve_task_node,
    callback_node,
    retry_task_node,
    revoke_task,
    skip_task_node,
)
from tasks.models import TaskInstance
from users.display import get_user_display_name

from .config_schema import resolve_effective_feishu_credentials
from .feishu_api import build_markdown_card, update_card_message
from .oauth import find_platform_user_by_open_id
from .ws_bridge import forward_to_legacy_ws_client

logger = logging.getLogger("django")


def _callback_bamboo_node(
    node_id: str,
    node_version: str,
    payload: dict,
) -> tuple[bool, str]:
    try:
        return callback_node(node_id=node_id, version=node_version, data=payload)
    except Exception as exc:
        return False, str(exc)


def _build_resolved_action_card(
    *,
    title: str,
    message: str,
    status_line: str,
    template: str,
    detail_url: str = "",
) -> dict:
    combined = f"{message}\n\n---\n{status_line}" if message else status_line
    return build_markdown_card(
        title=title,
        content=combined,
        template=template,
        detail_url=detail_url,
    )


def _handle_task_intervention_callback(
    action_value: dict,
    operator_open_id: str,
    message_id: str,
    credentials: dict | None = None,
) -> dict:
    raw_task_id = action_value.get("task_id")
    backend_node_id = str(action_value.get("backend_node_id") or "").strip()
    intervention_action = str(action_value.get("intervention_action") or "").strip().lower()

    if not raw_task_id or intervention_action not in {"retry", "skip", "revoke"}:
        return {"toast": {"type": "error", "content": "人工介入回调参数不完整"}}

    task = (
        TaskInstance.objects.select_related("workflow", "workflow__project", "created_by")
        .filter(id=raw_task_id)
        .first()
    )
    if task is None:
        return {"toast": {"type": "error", "content": "目标任务不存在或已被删除"}}

    project = getattr(getattr(task, "workflow", None), "project", None)
    resolved_credentials = credentials or resolve_effective_feishu_credentials(project)
    user = find_platform_user_by_open_id(operator_open_id, project=project, credentials=resolved_credentials)
    if user is None:
        return {"toast": {"type": "error", "content": "请先在 TaskNexus 绑定飞书账号后再操作任务"}}

    if project is not None:
        try:
            check_project_permission(user, project, "task.operate", task)
        except PermissionDenied:
            return {"toast": {"type": "error", "content": "你无权操作该任务"}}

    if intervention_action == "retry":
        ok, error_message = retry_task_node(task, backend_node_id)
        action_label = "重试节点"
        result_template = "green"
    elif intervention_action == "skip":
        ok, error_message = skip_task_node(task, backend_node_id)
        action_label = "跳过节点"
        result_template = "blue"
    else:
        ok, error_message = revoke_task(task)
        action_label = "终止任务"
        result_template = "red"

    if not ok:
        return {"toast": {"type": "error", "content": error_message or f"{action_label}失败"}}

    operator_name = get_user_display_name(user) or user.username
    card_title = str(action_value.get("card_title") or f"任务 #{task.id} 人工介入")
    card_message = str(action_value.get("card_message") or "")
    detail_url = str(action_value.get("detail_url") or "")
    result_card = _build_resolved_action_card(
        title=card_title,
        message=card_message,
        status_line=f"**处理结果**：✅ 已由 **{operator_name}** 执行「{action_label}」",
        template=result_template,
        detail_url=detail_url,
    )
    if message_id:
        update_card_message(message_id, result_card, credentials=resolved_credentials)
    return {
        "toast": {"type": "success", "content": f"已执行{action_label}"},
        "card": {"type": "raw", "data": result_card},
    }


def _handle_manual_approval_gate_callback(
    action_value: dict,
    form_value: dict,
    operator_open_id: str,
    message_id: str,
    credentials: dict | None = None,
) -> dict:
    raw_task_id = action_value.get("task_id")
    backend_node_id = str(action_value.get("backend_node_id") or "").strip()
    gate_action = str(action_value.get("gate_action") or "").strip().lower()

    if not raw_task_id or not backend_node_id or gate_action not in {"approve", "reject"}:
        return {"toast": {"type": "error", "content": "人工确认卡点回调参数不完整"}}

    task = (
        TaskInstance.objects.select_related("workflow", "workflow__project", "created_by")
        .filter(id=raw_task_id)
        .first()
    )
    if task is None:
        return {"toast": {"type": "error", "content": "目标任务不存在或已被删除"}}

    project = getattr(getattr(task, "workflow", None), "project", None)
    resolved_credentials = credentials or resolve_effective_feishu_credentials(project)
    user = find_platform_user_by_open_id(operator_open_id, project=project, credentials=resolved_credentials)
    if user is None:
        return {"toast": {"type": "error", "content": "请先在 TaskNexus 绑定飞书账号后再执行审批"}}

    if project is not None:
        try:
            check_project_permission(user, project, "task.operate", task)
        except PermissionDenied:
            return {"toast": {"type": "error", "content": "你无权审批该任务"}}

    operator_name = get_user_display_name(user) or user.username
    comment = str((form_value or {}).get("comment") or "").strip()
    ok, error_message = approve_task_node(
        task,
        backend_node_id,
        action=gate_action,
        operator=operator_name,
        comment=comment,
    )
    if not ok:
        return {"toast": {"type": "error", "content": error_message or "人工确认处理失败"}}

    approved = gate_action == "approve"
    status_text = "✅ 已批准放行" if approved else "❌ 已驳回"
    status_lines = [
        f"**审批结果**：{status_text}",
        f"**审批人**：{operator_name}",
    ]
    if comment:
        status_lines.append(f"**审批备注**：{comment}")

    card_title = str(action_value.get("card_title") or f"任务 #{task.id} 人工确认")
    card_message = str(action_value.get("card_message") or "")
    detail_url = str(action_value.get("detail_url") or "")
    result_card = _build_resolved_action_card(
        title=card_title,
        message=card_message,
        status_line="\n".join(status_lines),
        template="green" if approved else "red",
        detail_url=detail_url,
    )
    if message_id:
        update_card_message(message_id, result_card, credentials=resolved_credentials)
    return {
        "toast": {"type": "success", "content": "已批准放行" if approved else "已驳回"},
        "card": {"type": "raw", "data": result_card},
    }


def dispatch_card_callback(
    *,
    value: dict,
    operator_open_id: str,
    message_id: str,
    form_value: dict | None = None,
    input_value: str = "",
    option: str = "",
    options: list[str] | None = None,
    checked=None,
    chat_id: str = "",
    credentials: dict | None = None,
) -> dict:
    action_value = value if isinstance(value, dict) else {}
    normalized_form_value = form_value if isinstance(form_value, dict) else {}
    action_type = str(action_value.get("action_type") or "").strip()

    if action_type == "feishu_task_intervention":
        return _handle_task_intervention_callback(
            action_value,
            operator_open_id,
            message_id,
            credentials=credentials,
        )

    if action_type == "feishu_manual_approval_gate":
        return _handle_manual_approval_gate_callback(
            action_value,
            normalized_form_value,
            operator_open_id,
            message_id,
            credentials=credentials,
        )

    if action_type == "feishu_chatops_menu":
        from .bot_events import handle_bot_menu_event

        handle_bot_menu_event(
            {
                "event_key": str(action_value.get("event_key") or "help"),
                "operator_open_id": operator_open_id,
            },
            credentials or resolve_effective_feishu_credentials(None),
        )
        return {"toast": {"type": "info", "content": "正在获取最新信息..."}}

    client_id = str(action_value.get("client_id") or "").strip()
    node_id = str(action_value.get("node_id") or "").strip()
    node_version = str(action_value.get("node_version") or "").strip()

    if client_id and not node_id:
        action_payload: dict = {
            "value": action_value,
            "open_id": operator_open_id,
        }
        if normalized_form_value:
            action_payload["form_value"] = normalized_form_value
        if input_value:
            action_payload["input_value"] = input_value
        if option:
            action_payload["option"] = option
        if options:
            action_payload["options"] = options
        if checked is not None:
            action_payload["checked"] = checked

        forward_to_legacy_ws_client(
            client_id,
            {
                "type": "card_callback",
                "open_message_id": message_id,
                "action": action_payload,
            },
        )
        return {}

    if not node_id or not node_version:
        return {"toast": {"type": "error", "content": "回调缺少 client_id 或 node_id/node_version"}}

    callback_payload = dict(action_value)
    callback_payload["clicker_open_id"] = operator_open_id
    callback_payload["message_id"] = message_id
    if chat_id:
        callback_payload["chat_id"] = chat_id
    if normalized_form_value:
        callback_payload["form_value"] = normalized_form_value
    if input_value:
        callback_payload["input_value"] = input_value
    if option:
        callback_payload["option"] = option
    if options:
        callback_payload["options"] = options
    if checked is not None:
        callback_payload["checked"] = checked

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
