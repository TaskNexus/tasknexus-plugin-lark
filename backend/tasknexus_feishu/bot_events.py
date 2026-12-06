import json
import logging
import re

from rest_framework.exceptions import PermissionDenied

from config.permissions import check_project_permission
from plugin_system.sdk.tasks import create_and_start_task
from projects.models import Project
from tasks.models import TaskInstance
from time_utils.utils import localtime
from users.display import get_user_display_name
from workflows.models import WorkflowDefinition
from workflows.visibility import assert_user_can_view_workflow

from .config_schema import (
    resolve_effective_feishu_credentials,
    resolve_effective_site_url,
)
from .feishu_api import (
    build_markdown_card,
    invalidate_feishu_chats_cache,
    reply_interactive_card,
    send_interactive_card,
)
from .oauth import find_platform_user_by_open_id, get_accessible_projects_for_user

logger = logging.getLogger("django")

TASK_URL_PATTERN = re.compile(r"/tasks/(\d+)(?:[/?#]|$)")
WORKFLOW_URL_PATTERN = re.compile(r"/workflows/(\d+)(?:[/?#]|$)")
AT_MENTION_PATTERN = re.compile(r"@_user_\d+\s*")

STATUS_LABEL_MAP = {
    "CREATED": "待启动",
    "RUNNING": "运行中",
    "PAUSED": "已暂停",
    "FINISHED": "已完成",
    "FAILED": "执行失败",
    "REVOKED": "已终止",
}
STATUS_TEMPLATE_MAP = {
    "CREATED": "grey",
    "RUNNING": "blue",
    "PAUSED": "orange",
    "FINISHED": "green",
    "FAILED": "red",
    "REVOKED": "grey",
}


def handle_bot_chat_membership_change(credentials: dict | None = None) -> None:
    active = credentials or resolve_effective_feishu_credentials(None)
    invalidate_feishu_chats_cache(
        app_id=str(active.get("app_id") or ""),
        domain=str(active.get("domain") or "feishu"),
    )


def _format_task_summary_markdown(task: TaskInstance) -> str:
    workflow = task.workflow
    project_name = workflow.project.name if workflow and workflow.project else "-"
    workflow_name = workflow.name if workflow else "-"
    creator_name = get_user_display_name(task.created_by) if task.created_by else "Open API"
    status_code = str(task.status or "").upper()
    status_label = STATUS_LABEL_MAP.get(status_code, status_code)
    created_text = localtime(task.created_at).strftime("%Y-%m-%d %H:%M:%S") if task.created_at else "-"
    lines = [
        f"**所属项目**：{project_name}",
        f"**工作流**：{workflow_name}",
        f"**当前状态**：{status_label}",
        f"**创建人**：{creator_name}",
        f"**创建时间**：{created_text}",
    ]
    execution_data = task.execution_data if isinstance(task.execution_data, dict) else {}
    manual_state = execution_data.get("manual_intervention")
    if isinstance(manual_state, dict) and manual_state.get("status") == "waiting":
        lines.append("**待处理提醒**：⚠️ 当前存在失败节点等待人工介入")
    return "\n".join(lines)


def handle_url_preview_event(
    *,
    url: str,
    operator_open_id: str,
    credentials: dict | None = None,
) -> dict:
    resolved = credentials or resolve_effective_feishu_credentials(None)
    if not resolved.get("url_preview_enabled", True):
        return {}
    normalized_url = str(url or "").strip()
    if not normalized_url:
        return {}

    user = find_platform_user_by_open_id(operator_open_id, credentials=resolved)
    if user is None:
        return {}

    task_match = TASK_URL_PATTERN.search(normalized_url)
    if task_match:
        task_id = int(task_match.group(1))
        task = (
            TaskInstance.objects.select_related("workflow", "workflow__project", "created_by")
            .filter(id=task_id)
            .first()
        )
        if task is None or task.workflow is None:
            return {}
        try:
            if task.workflow.project is not None:
                check_project_permission(user, task.workflow.project, "project.view")
            assert_user_can_view_workflow(user, task.workflow)
        except PermissionDenied:
            return {}

        status_code = str(task.status or "").upper()
        status_label = STATUS_LABEL_MAP.get(status_code, status_code)
        card = build_markdown_card(
            title=f"任务 #{task.id} · {task.name}",
            content=_format_task_summary_markdown(task),
            template=STATUS_TEMPLATE_MAP.get(status_code, "blue"),
            detail_url=normalized_url,
            detail_button_text="打开任务详情",
        )
        return {
            "inline": {
                "title": f"[{status_label}] 任务 #{task.id} {task.name}",
                "url": normalized_url,
            },
            "card": {"type": "raw", "data": card},
        }

    workflow_match = WORKFLOW_URL_PATTERN.search(normalized_url)
    if workflow_match:
        workflow_id = int(workflow_match.group(1))
        workflow = WorkflowDefinition.objects.select_related("project").filter(id=workflow_id).first()
        if workflow is None:
            return {}
        try:
            if workflow.project is not None:
                check_project_permission(user, workflow.project, "project.view")
            assert_user_can_view_workflow(user, workflow)
        except PermissionDenied:
            return {}

        project_name = workflow.project.name if workflow.project else "-"
        description = str(workflow.description or "").strip() or "无描述"
        card = build_markdown_card(
            title=f"工作流 #{workflow.id} · {workflow.name}",
            content=f"**所属项目**：{project_name}\n**说明**：{description}",
            template="blue",
            detail_url=normalized_url,
            detail_button_text="查看工作流",
        )
        return {
            "inline": {"title": f"工作流 · {workflow.name}", "url": normalized_url},
            "card": {"type": "raw", "data": card},
        }

    return {}


def _build_help_card() -> dict:
    return {
        "schema": "2.0",
        "config": {"update_multi": True, "width_mode": "fill"},
        "header": {
            "title": {"tag": "plain_text", "content": "🤖 TaskNexus 飞书助手指令指南"},
            "template": "blue",
        },
        "body": {
            "elements": [
                {
                    "tag": "markdown",
                    "content": (
                        "支持以下常用指令（单聊直接发送，群聊请 `@机器人` 后发送）：\n"
                        "- `/running`：查看你所在项目正在运行的任务\n"
                        "- `/pending`：查看待人工介入的任务\n"
                        "- `/task <任务ID>`：查看指定任务详情与状态\n"
                        "- `/run <工作流ID>`：使用默认参数快捷启动工作流\n"
                        "- `/help`：显示本帮助卡片"
                    ),
                },
                {"tag": "hr"},
                {
                    "tag": "button",
                    "text": {"tag": "plain_text", "content": "运行中任务"},
                    "type": "primary",
                    "behaviors": [
                        {
                            "type": "callback",
                            "value": {"action_type": "feishu_chatops_menu", "event_key": "running_tasks"},
                        }
                    ],
                },
                {
                    "tag": "button",
                    "text": {"tag": "plain_text", "content": "待我处理"},
                    "type": "default",
                    "behaviors": [
                        {
                            "type": "callback",
                            "value": {"action_type": "feishu_chatops_menu", "event_key": "pending_actions"},
                        }
                    ],
                },
            ]
        },
    }


def _build_running_tasks_card(user, credentials: dict, pending_only: bool = False) -> dict:
    site_url = resolve_effective_site_url(credentials)
    projects = list(get_accessible_projects_for_user(user))
    project_ids = [project.id for project in projects]
    if not project_ids:
        return build_markdown_card(
            title="运行中任务" if not pending_only else "待处理任务",
            content="当前账号暂无可访问的项目。",
            template="grey",
        )

    queryset = (
        TaskInstance.objects.select_related("workflow", "workflow__project", "created_by")
        .filter(workflow__project_id__in=project_ids, status="RUNNING")
        .order_by("-created_at")
    )
    tasks = list(queryset[:20])
    if pending_only:
        tasks = [
            task
            for task in tasks
            if isinstance(task.execution_data, dict)
            and isinstance(task.execution_data.get("manual_intervention"), dict)
            and task.execution_data["manual_intervention"].get("status") == "waiting"
        ]

    title = "⚠️ 待人工介入任务" if pending_only else "🚀 当前运行中任务"
    if not tasks:
        return build_markdown_card(
            title=title,
            content="当前没有符合条件的任务。",
            template="green" if pending_only else "grey",
        )

    lines = []
    for task in tasks[:10]:
        project_name = task.workflow.project.name if task.workflow and task.workflow.project else "-"
        link_text = f"[{task.name}]({site_url}/tasks/{task.id})" if site_url else task.name
        lines.append(f"- `#{task.id}` {link_text}（{project_name}）")
    return build_markdown_card(
        title=f"{title}（共 {len(tasks)} 项）",
        content="\n".join(lines),
        template="orange" if pending_only else "blue",
    )


def _execute_chatops_command(command_text: str, sender_open_id: str, credentials: dict) -> dict | None:
    cleaned = AT_MENTION_PATTERN.sub("", str(command_text or "")).strip()
    if not cleaned:
        return None
    parts = cleaned.split()
    verb = parts[0].lower()

    if verb in {"/help", "help", "帮助"}:
        return _build_help_card()

    if verb not in {"/running", "/pending", "/task", "/status", "/run"}:
        return None

    user = find_platform_user_by_open_id(sender_open_id, credentials=credentials)
    if user is None:
        return build_markdown_card(
            title="尚未绑定 TaskNexus 账号",
            content="请先在 TaskNexus「个人设置 → 飞书账号」完成绑定，再使用飞书机器人指令。",
            template="orange",
        )

    if verb == "/running":
        return _build_running_tasks_card(user, credentials, pending_only=False)

    if verb == "/pending":
        return _build_running_tasks_card(user, credentials, pending_only=True)

    if verb in {"/task", "/status"}:
        if len(parts) < 2 or not parts[1].isdigit():
            return build_markdown_card(
                title="指令参数格式错误",
                content="请使用 `/task <任务ID>`，例如 `/task 128`。",
                template="orange",
            )
        task_id = int(parts[1])
        task = (
            TaskInstance.objects.select_related("workflow", "workflow__project", "created_by")
            .filter(id=task_id)
            .first()
        )
        if task is None or task.workflow is None:
            return build_markdown_card(
                title=f"任务 #{task_id} 不存在",
                content="未找到对应的任务记录。",
                template="red",
            )
        try:
            if task.workflow.project is not None:
                check_project_permission(user, task.workflow.project, "project.view")
            assert_user_can_view_workflow(user, task.workflow)
        except PermissionDenied:
            return build_markdown_card(
                title="无访问权限",
                content=f"你无权查看任务 #{task_id}。",
                template="red",
            )
        site_url = resolve_effective_site_url(credentials)
        detail_url = f"{site_url}/tasks/{task.id}" if site_url else ""
        status_code = str(task.status or "").upper()
        return build_markdown_card(
            title=f"任务 #{task.id} · {task.name}",
            content=_format_task_summary_markdown(task),
            template=STATUS_TEMPLATE_MAP.get(status_code, "blue"),
            detail_url=detail_url,
        )

    if verb == "/run":
        if len(parts) < 2 or not parts[1].isdigit():
            return build_markdown_card(
                title="指令参数格式错误",
                content="请使用 `/run <工作流ID>`，例如 `/run 12`。",
                template="orange",
            )
        workflow_id = int(parts[1])
        workflow = WorkflowDefinition.objects.select_related("project").filter(id=workflow_id).first()
        if workflow is None:
            return build_markdown_card(
                title=f"工作流 #{workflow_id} 不存在",
                content="未找到对应的工作流定义。",
                template="red",
            )
        try:
            if workflow.project is not None:
                check_project_permission(user, workflow.project, "task.create")
            assert_user_can_view_workflow(user, workflow)
        except PermissionDenied:
            return build_markdown_card(
                title="无触发权限",
                content=f"你无权触发工作流「{workflow.name}」。",
                template="red",
            )
        task, started, error_message = create_and_start_task(
            workflow=workflow,
            user=user,
            name=f"{workflow.name} (飞书快捷触发)",
            params={},
            notify_channels={"feishu": {"enabled": True, "targets": [sender_open_id]}},
        )
        site_url = resolve_effective_site_url(credentials)
        detail_url = f"{site_url}/tasks/{task.id}" if site_url else ""
        if not started:
            return build_markdown_card(
                title=f"启动工作流失败：{workflow.name}",
                content=f"任务 #{task.id} 创建后启动失败：{error_message or '请前往网页端补充必填参数后启动。'}",
                template="red",
                detail_url=detail_url,
            )
        return build_markdown_card(
            title=f"✅ 已触发工作流：{workflow.name}",
            content=f"任务 `#{task.id}` 已开始执行，任务终态与人工介入将自动通知你。",
            template="green",
            detail_url=detail_url,
        )

    return None


def _extract_text_from_message_content(message_type: str, raw_content: str) -> str:
    if message_type != "text":
        return ""
    try:
        parsed = json.loads(raw_content or "{}")
    except json.JSONDecodeError:
        return str(raw_content or "").strip()
    if isinstance(parsed, dict):
        return str(parsed.get("text") or "").strip()
    return ""


def handle_im_message_event(event_payload: dict, credentials: dict | None = None) -> bool:
    resolved = credentials or resolve_effective_feishu_credentials(None)
    if not resolved.get("chatops_enabled", True):
        return False
    if str(event_payload.get("sender_type") or "").lower() == "app":
        return False

    sender_open_id = str(event_payload.get("sender_open_id") or "").strip()
    message_id = str(event_payload.get("message_id") or "").strip()
    chat_id = str(event_payload.get("chat_id") or "").strip()
    text = _extract_text_from_message_content(
        str(event_payload.get("message_type") or ""),
        str(event_payload.get("content") or ""),
    )
    if not sender_open_id or not text:
        return False

    card = _execute_chatops_command(text, sender_open_id, resolved)
    if card is None:
        return False

    try:
        if message_id:
            reply_interactive_card(
                message_id,
                card,
                reply_in_thread=False,
                credentials=resolved,
            )
        elif chat_id:
            send_interactive_card("chat_id", chat_id, card, credentials=resolved)
        else:
            send_interactive_card("open_id", sender_open_id, card, credentials=resolved)
        return True
    except Exception as exc:
        logger.warning("飞书 ChatOps 回复卡片失败: %s", exc)
        return False


def handle_bot_menu_event(event_payload: dict, credentials: dict | None = None) -> bool:
    resolved = credentials or resolve_effective_feishu_credentials(None)
    if not resolved.get("chatops_enabled", True):
        return False
    event_key = str(event_payload.get("event_key") or "").strip().lower()
    operator_open_id = str(event_payload.get("operator_open_id") or "").strip()
    if not operator_open_id:
        return False

    command_map = {
        "help": "/help",
        "running_tasks": "/running",
        "pending_actions": "/pending",
    }
    command = command_map.get(event_key, "/help")
    card = _execute_chatops_command(command, operator_open_id, resolved)
    if card is None:
        return False
    try:
        send_interactive_card("open_id", operator_open_id, card, credentials=resolved)
        return True
    except Exception as exc:
        logger.warning("飞书机器人菜单响应失败: %s", exc)
        return False


def handle_bot_p2p_entered_event(event_payload: dict, credentials: dict | None = None) -> bool:
    resolved = credentials or resolve_effective_feishu_credentials(None)
    if not resolved.get("chatops_enabled", True):
        return False
    operator_open_id = str(event_payload.get("operator_open_id") or "").strip()
    if not operator_open_id:
        return False
    try:
        send_interactive_card("open_id", operator_open_id, _build_help_card(), credentials=resolved)
        return True
    except Exception as exc:
        logger.warning("发送飞书单聊欢迎卡片失败: %s", exc)
        return False
