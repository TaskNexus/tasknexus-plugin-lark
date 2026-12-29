from __future__ import annotations

import base64

from config.permissions import check_project_permission
from plugin_system.base import PluginMcpTool
from projects.models import Project
from users.models import ExternalUserIdentity

from .approval_v4 import create_approval_instance, get_approval_instance
from .config_schema import (
    PLUGIN_ID,
    URGENT_MODE_NONE,
    resolve_effective_feishu_credentials,
)
from .gateway_client import fetch_gateway_status
from .feishu_api import (
    build_markdown_card,
    fetch_visible_feishu_chats,
    fetch_visible_feishu_users,
    reply_interactive_card,
    send_file_message,
    send_interactive_card,
    send_urgent_notification,
    upload_feishu_file,
)
from .notifications import prepare_links_with_feishu_qrcodes
from .oauth import resolve_user_open_id


def _resolve_authorized_project(user, raw_project_id):
    if raw_project_id in (None, ""):
        return None
    project = Project.objects.get(id=int(raw_project_id))
    check_project_permission(user, project, "project.view")
    return project


def build_feishu_mcp_tools() -> list[PluginMcpTool]:
    def feishu_get_status(user, arguments):
        project = _resolve_authorized_project(user, arguments.get("project_id"))
        credentials = resolve_effective_feishu_credentials(project)
        app_id = credentials.get("app_id", "")
        worker, managed_service = fetch_gateway_status(app_id=app_id)
        return {
            "configured": bool(app_id and credentials.get("app_secret")),
            "source": credentials.get("source"),
            "domain": credentials.get("domain"),
            "app_id": app_id,
            "callback_mode": credentials.get("callback_mode"),
            "worker": worker,
            "managed_service": managed_service,
        }

    def feishu_list_chats(user, arguments):
        project = _resolve_authorized_project(user, arguments.get("project_id"))
        keyword = str(arguments.get("keyword") or "").strip()
        return fetch_visible_feishu_chats(project=project, keyword=keyword)

    def feishu_list_users(user, arguments):
        project = _resolve_authorized_project(user, arguments.get("project_id"))
        credentials = resolve_effective_feishu_credentials(project)
        scope = str(credentials.get("identity_scope") or "")
        keyword = str(arguments.get("keyword") or "").strip().lower()

        users_by_open_id: dict[str, dict] = {}
        identities = (
            ExternalUserIdentity.objects.select_related("user")
            .filter(provider=PLUGIN_ID, scope=scope)
            .exclude(external_id="")
        )
        for identity in identities:
            users_by_open_id[identity.external_id] = {
                "open_id": identity.external_id,
                "name": identity.display_name or identity.user.first_name or identity.user.username,
                "username": identity.user.username,
                "source": "bound",
            }

        visible = fetch_visible_feishu_users(credentials=credentials)
        for item in visible.get("users") or []:
            open_id = item["open_id"]
            if open_id not in users_by_open_id:
                users_by_open_id[open_id] = {
                    "open_id": open_id,
                    "name": item["name"],
                    "username": "",
                    "source": "directory",
                }

        items = list(users_by_open_id.values())
        if keyword:
            items = [
                item
                for item in items
                if keyword in item["name"].lower()
                or keyword in item["open_id"].lower()
                or keyword in item["username"].lower()
            ]
        items.sort(key=lambda item: item["name"].lower())
        return {"users": items}

    def feishu_send_card(user, arguments):
        project = _resolve_authorized_project(user, arguments.get("project_id"))
        receive_id_type = str(arguments.get("receive_id_type") or "chat_id").strip()
        receive_id = str(arguments.get("receive_id") or "").strip()
        title = str(arguments.get("title") or "TaskNexus 通知").strip()
        content = str(arguments.get("content") or "").strip()
        template = str(arguments.get("template") or "blue").strip()
        detail_url = str(arguments.get("detail_url") or "").strip()
        reply_to_message_id = str(arguments.get("reply_to_message_id") or "").strip()
        urgent_type = str(arguments.get("urgent_type") or URGENT_MODE_NONE).strip().lower()
        urgent_open_ids = arguments.get("urgent_open_ids") or []
        raw_links = arguments.get("links") or []
        prepared_links = (
            prepare_links_with_feishu_qrcodes(raw_links, project=project)
            if raw_links
            else []
        )

        card = build_markdown_card(
            title=title,
            content=content,
            template=template,
            detail_url=detail_url,
            subtitle=str(arguments.get("subtitle") or "").strip(),
            status_tag=str(arguments.get("status_tag") or "").strip(),
            status_tag_color=str(arguments.get("status_tag_color") or "").strip(),
            icon_token=str(arguments.get("icon_token") or "").strip(),
            summary=str(arguments.get("summary") or "").strip(),
            links=prepared_links,
            error_summary=str(arguments.get("error_summary") or "").strip(),
            footer_left=str(arguments.get("footer_left") or "").strip(),
            footer_right=str(arguments.get("footer_right") or "").strip(),
            include_detail_button=arguments.get("include_detail_button", True) is not False,
        )
        if reply_to_message_id:
            sent = reply_interactive_card(
                reply_to_message_id,
                card,
                reply_in_thread=True,
                project=project,
            )
        else:
            sent = send_interactive_card(receive_id_type, receive_id, card, project=project)

        message_id = str(sent.get("message_id") or "").strip()
        urgent_sent = False
        if urgent_type != URGENT_MODE_NONE and message_id:
            target_urgent = list(urgent_open_ids)
            if not target_urgent and receive_id_type == "open_id":
                target_urgent = [receive_id]
            if target_urgent:
                send_urgent_notification(message_id, target_urgent, urgent_type=urgent_type, project=project)
                urgent_sent = True

        return {
            "sent": True,
            "message_id": message_id,
            "urgent_sent": urgent_sent,
        }

    def feishu_send_file(user, arguments):
        project = _resolve_authorized_project(user, arguments.get("project_id"))
        receive_id_type = str(arguments.get("receive_id_type") or "chat_id").strip()
        receive_id = str(arguments.get("receive_id") or "").strip()
        filename = str(arguments.get("filename") or "report.txt").strip()
        file_type = str(arguments.get("file_type") or "").strip()
        if arguments.get("content_base64"):
            file_bytes = base64.b64decode(str(arguments["content_base64"]))
        else:
            file_bytes = str(arguments.get("content_text") or "").encode("utf-8")

        file_key = upload_feishu_file(file_bytes, filename, file_type=file_type, project=project)
        sent = send_file_message(receive_id_type, receive_id, file_key, project=project)
        return {
            "sent": True,
            "file_key": file_key,
            "message_id": str(sent.get("message_id") or "").strip(),
        }

    def feishu_create_approval(user, arguments):
        project = _resolve_authorized_project(user, arguments.get("project_id"))
        approval_code = str(arguments.get("approval_code") or "").strip()
        open_id = str(arguments.get("open_id") or "").strip() or resolve_user_open_id(user, project=project)
        form = arguments.get("form") or []
        node_approvers = arguments.get("node_approver_open_id_list")
        return create_approval_instance(
            approval_code=approval_code,
            open_id=open_id,
            form=form,
            node_approver_open_id_list=node_approvers,
            project=project,
        )

    def feishu_get_approval(user, arguments):
        project = _resolve_authorized_project(user, arguments.get("project_id"))
        instance_code = str(arguments.get("instance_code") or "").strip()
        return get_approval_instance(instance_code, project=project)

    return [
        PluginMcpTool(
            name="feishu_get_status",
            description="Check Feishu/Lark integration configuration status and WebSocket long-connection worker health.",
            input_schema={
                "type": "object",
                "properties": {"project_id": {"type": "integer"}},
                "additionalProperties": False,
            },
            handler=feishu_get_status,
        ),
        PluginMcpTool(
            name="feishu_list_chats",
            description="List Feishu/Lark group chats that the bot has joined.",
            input_schema={
                "type": "object",
                "properties": {
                    "project_id": {"type": "integer"},
                    "keyword": {"type": "string"},
                },
                "additionalProperties": False,
            },
            handler=feishu_list_chats,
        ),
        PluginMcpTool(
            name="feishu_list_users",
            description="List Feishu/Lark users from bound accounts and visible directory.",
            input_schema={
                "type": "object",
                "properties": {
                    "project_id": {"type": "integer"},
                    "keyword": {"type": "string"},
                },
                "additionalProperties": False,
            },
            handler=feishu_list_users,
        ),
        PluginMcpTool(
            name="feishu_send_card",
            description="Send a Feishu/Lark Card 2.0 markdown notification to a user or group chat, optionally replying in thread or sending an urgent buzz.",
            input_schema={
                "type": "object",
                "required": ["receive_id_type", "receive_id", "content"],
                "properties": {
                    "project_id": {"type": "integer"},
                    "receive_id_type": {"type": "string", "enum": ["open_id", "chat_id"]},
                    "receive_id": {"type": "string"},
                    "title": {"type": "string"},
                    "subtitle": {"type": "string"},
                    "status_tag": {"type": "string"},
                    "status_tag_color": {"type": "string"},
                    "icon_token": {"type": "string"},
                    "summary": {"type": "string"},
                    "content": {"type": "string"},
                    "template": {"type": "string"},
                    "detail_url": {"type": "string"},
                    "include_detail_button": {"type": "boolean"},
                    "error_summary": {"type": "string"},
                    "footer_left": {"type": "string"},
                    "footer_right": {"type": "string"},
                    "links": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "required": ["url"],
                            "properties": {
                                "label": {"type": "string"},
                                "subtitle": {"type": "string"},
                                "url": {"type": "string"},
                                "show_qrcode": {"type": "boolean"},
                                "qrcode_caption": {"type": "string"},
                            },
                            "additionalProperties": False,
                        },
                    },
                    "reply_to_message_id": {"type": "string"},
                    "urgent_type": {"type": "string", "enum": ["none", "app", "sms", "phone"]},
                    "urgent_open_ids": {"type": "array", "items": {"type": "string"}},
                },
                "additionalProperties": False,
            },
            handler=feishu_send_card,
        ),
        PluginMcpTool(
            name="feishu_send_file",
            description="Upload a text/log/report file (up to 30MB) and send it as a Feishu/Lark file message.",
            input_schema={
                "type": "object",
                "required": ["receive_id_type", "receive_id", "filename"],
                "properties": {
                    "project_id": {"type": "integer"},
                    "receive_id_type": {"type": "string", "enum": ["open_id", "chat_id"]},
                    "receive_id": {"type": "string"},
                    "filename": {"type": "string"},
                    "file_type": {"type": "string"},
                    "content_text": {"type": "string"},
                    "content_base64": {"type": "string"},
                },
                "additionalProperties": False,
            },
            handler=feishu_send_file,
        ),
        PluginMcpTool(
            name="feishu_create_approval",
            description="Create a native Feishu Approval Center (approval/v4) instance.",
            input_schema={
                "type": "object",
                "required": ["approval_code"],
                "properties": {
                    "project_id": {"type": "integer"},
                    "approval_code": {"type": "string"},
                    "open_id": {"type": "string"},
                    "form": {"type": ["array", "string"]},
                    "node_approver_open_id_list": {"type": "array", "items": {"type": "object"}},
                },
                "additionalProperties": False,
            },
            handler=feishu_create_approval,
        ),
        PluginMcpTool(
            name="feishu_get_approval",
            description="Query status and timeline of a Feishu Approval Center (approval/v4) instance.",
            input_schema={
                "type": "object",
                "required": ["instance_code"],
                "properties": {
                    "project_id": {"type": "integer"},
                    "instance_code": {"type": "string"},
                },
                "additionalProperties": False,
            },
            handler=feishu_get_approval,
        ),
    ]
