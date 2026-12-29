import logging
import threading

from django.contrib.auth import get_user_model
from django.core.cache import cache

from plugin_system.sdk.tasks import (
    build_manual_intervention_payload,
    build_task_notification_payload,
    generate_qrcode_png_bytes,
    get_failed_node_error_summary,
    get_task_node_intervention_capabilities,
)
from users.models import ExternalUserIdentity

from .config_schema import (
    PLUGIN_ID,
    URGENT_MODE_NONE,
    VALID_URGENT_MODES,
    get_feishu_project_runtime_config,
    resolve_effective_feishu_credentials,
    resolve_effective_site_url,
)
from .feishu_api import (
    MAX_CARD_QRCODE_LINKS,
    build_markdown_card,
    reply_interactive_card,
    require_tenant_access_token,
    resolve_open_ids_by_emails,
    send_custom_webhook_card,
    send_interactive_card,
    send_urgent_notification,
    upload_feishu_image,
)
from .oauth import resolve_user_open_id

logger = logging.getLogger("django")
User = get_user_model()

TASK_THREAD_CACHE_PREFIX = "tasknexus:feishu:task_threads:"
TASK_THREAD_CACHE_TTL_SECONDS = 7 * 86400


def _task_project(task):
    workflow = getattr(task, "workflow", None)
    return getattr(workflow, "project", None)


def _task_detail_url(task_id: int, credentials: dict) -> str:
    site_url = resolve_effective_site_url(credentials)
    if not site_url:
        return ""
    return f"{site_url}/tasks/{task_id}"


def _collect_feishu_open_ids(task) -> list[str]:
    targets = _collect_feishu_targets(task)
    return targets["open_ids"]


def _collect_feishu_targets(task) -> dict:
    project = _task_project(task)
    credentials = resolve_effective_feishu_credentials(project)
    project_config = get_feishu_project_runtime_config(project)
    identity_scope = str(credentials.get("identity_scope") or "")

    open_ids: list[str] = []
    seen_open_ids: set[str] = set()
    chat_ids: list[str] = []
    seen_chat_ids: set[str] = set()

    def add_open_id(value: str) -> None:
        cleaned = str(value or "").strip()
        if cleaned and cleaned not in seen_open_ids:
            seen_open_ids.add(cleaned)
            open_ids.append(cleaned)

    def add_chat_id(value: str) -> None:
        cleaned = str(value or "").strip()
        if cleaned and cleaned not in seen_chat_ids:
            seen_chat_ids.add(cleaned)
            chat_ids.append(cleaned)

    if getattr(task, "notify_enabled", False) and getattr(task, "notify_user_ids", None):
        user_ids = list(task.notify_user_ids)
        identities = ExternalUserIdentity.objects.filter(
            user_id__in=user_ids,
            provider=PLUGIN_ID,
            scope=identity_scope,
        ).exclude(external_id="")
        bound_user_ids: set[int] = set()
        for identity in identities:
            bound_user_ids.add(identity.user_id)
            add_open_id(identity.external_id)

        missing_user_ids = [user_id for user_id in user_ids if user_id not in bound_user_ids]
        if missing_user_ids and credentials.get("auto_match_email", True):
            emails = [
                str(email).strip().lower()
                for email in User.objects.filter(id__in=missing_user_ids).values_list("email", flat=True)
                if str(email or "").strip()
            ]
            for resolved_open_id in resolve_open_ids_by_emails(emails, credentials=credentials).values():
                add_open_id(resolved_open_id)

    notify_channels = getattr(task, "notify_channels", None)
    feishu_channel = notify_channels.get(PLUGIN_ID) if isinstance(notify_channels, dict) else None
    urgent_mode = project_config.get("default_urgent_mode", URGENT_MODE_NONE)
    use_webhook = False

    if isinstance(feishu_channel, dict):
        if feishu_channel.get("enabled"):
            for raw_target in feishu_channel.get("targets") or []:
                cleaned = str(raw_target or "").strip()
                if cleaned.startswith("oc_"):
                    add_chat_id(cleaned)
                else:
                    add_open_id(cleaned)
            for raw_chat in feishu_channel.get("chat_ids") or []:
                add_chat_id(raw_chat)
            raw_urgent = str(feishu_channel.get("urgent_mode") or "").strip().lower()
            if raw_urgent in VALID_URGENT_MODES:
                urgent_mode = raw_urgent
            if "use_webhook" in feishu_channel:
                use_webhook = bool(feishu_channel.get("use_webhook"))
            else:
                use_webhook = bool(project_config.get("webhook_enabled") and project_config.get("webhook_url"))
    elif project_config.get("default_notify_enabled"):
        for raw_open_id in project_config.get("default_notify_open_ids") or []:
            add_open_id(raw_open_id)
        for raw_chat_id in project_config.get("default_notify_chat_ids") or []:
            add_chat_id(raw_chat_id)
        use_webhook = bool(project_config.get("webhook_enabled") and project_config.get("webhook_url"))

    return {
        "open_ids": open_ids,
        "chat_ids": chat_ids,
        "urgent_mode": urgent_mode,
        "thread_aggregation_enabled": bool(project_config.get("thread_aggregation_enabled", True)),
        "use_webhook": use_webhook,
        "webhook_url": str(project_config.get("webhook_url") or "").strip(),
        "webhook_secret": str(project_config.get("webhook_secret") or "").strip(),
        "credentials": credentials,
    }


def _load_task_thread_map(task_id: int) -> dict[str, str]:
    cached = cache.get(f"{TASK_THREAD_CACHE_PREFIX}{task_id}")
    return dict(cached) if isinstance(cached, dict) else {}


def _save_task_thread_map(task_id: int, thread_map: dict[str, str]) -> None:
    cache.set(f"{TASK_THREAD_CACHE_PREFIX}{task_id}", thread_map, timeout=TASK_THREAD_CACHE_TTL_SECONDS)


def build_manual_intervention_card(
    *,
    task_id: int,
    project_id: int | None,
    backend_node_id: str,
    title: str,
    message: str,
    card_color: str,
    capabilities: dict[str, bool],
    error_summary: str = "",
    detail_url: str = "",
    include_interactive_actions: bool = True,
) -> dict:
    elements: list[dict] = [{"tag": "markdown", "content": message}]
    if error_summary:
        elements.append(
            {
                "tag": "collapsible_panel",
                "expanded": False,
                "header": {
                    "title": {"tag": "plain_text", "content": "失败节点错误摘要（点击展开）"}
                },
                "border": {"color": "red"},
                "elements": [{"tag": "markdown", "content": f"```\n{error_summary}\n```"}],
            }
        )

    action_buttons: list[dict] = []
    if include_interactive_actions:
        base_value = {
            "action_type": "feishu_task_intervention",
            "task_id": task_id,
            "project_id": project_id,
            "backend_node_id": backend_node_id,
            "card_title": title,
            "card_message": message,
            "detail_url": detail_url,
        }
        if capabilities.get("can_retry"):
            action_buttons.append(
                {
                    "tag": "button",
                    "text": {"tag": "plain_text", "content": "重试节点"},
                    "type": "primary",
                    "behaviors": [
                        {
                            "type": "callback",
                            "value": {**base_value, "intervention_action": "retry"},
                        }
                    ],
                }
            )
        if capabilities.get("can_skip"):
            action_buttons.append(
                {
                    "tag": "button",
                    "text": {"tag": "plain_text", "content": "跳过节点"},
                    "type": "default",
                    "behaviors": [
                        {
                            "type": "callback",
                            "value": {**base_value, "intervention_action": "skip"},
                        }
                    ],
                }
            )
        if capabilities.get("can_revoke"):
            action_buttons.append(
                {
                    "tag": "button",
                    "text": {"tag": "plain_text", "content": "终止任务"},
                    "type": "danger",
                    "behaviors": [
                        {
                            "type": "callback",
                            "value": {**base_value, "intervention_action": "revoke"},
                        }
                    ],
                }
            )

    if detail_url:
        action_buttons.append(
            {
                "tag": "button",
                "text": {"tag": "plain_text", "content": "查看任务详情"},
                "type": "default",
                "behaviors": [{"type": "open_url", "default_url": detail_url}],
            }
        )

    if action_buttons:
        elements.append({"tag": "hr"})
        elements.extend(action_buttons)

    return {
        "schema": "2.0",
        "config": {"update_multi": True, "width_mode": "fill"},
        "header": {
            "title": {"tag": "plain_text", "content": title},
            "template": card_color or "orange",
        },
        "body": {"elements": elements},
    }


def build_waiting_approval_card(
    *,
    task_id: int,
    project_id: int | None,
    backend_node_id: str,
    task_name: str,
    workflow_name: str,
    approval_title: str,
    instructions: str,
    detail_url: str = "",
    include_interactive_actions: bool = True,
) -> dict:
    title = f"🛡️ 待人工确认：{approval_title or '人工确认卡点'}"
    lines = [
        f"**工作流**：{workflow_name}",
        f"**任务**：{task_name} (#{task_id})",
    ]
    if instructions:
        lines.append(f"**核对说明**：\n{instructions}")
    content = "\n".join(lines)

    elements: list[dict] = [{"tag": "markdown", "content": content}]
    if include_interactive_actions:
        base_value = {
            "action_type": "feishu_manual_approval_gate",
            "task_id": task_id,
            "project_id": project_id,
            "backend_node_id": backend_node_id,
            "card_title": title,
            "card_message": content,
            "detail_url": detail_url,
        }
        elements.append({"tag": "hr"})
        elements.append(
            {
                "tag": "form",
                "name": "manual_approval_form",
                "elements": [
                    {
                        "tag": "input",
                        "name": "comment",
                        "placeholder": {"tag": "plain_text", "content": "可选：填写审批备注或驳回原因"},
                        "width": "fill",
                    },
                    {
                        "tag": "button",
                        "name": "approve_button",
                        "text": {"tag": "plain_text", "content": "批准放行"},
                        "type": "primary",
                        "form_action_type": "submit",
                        "behaviors": [
                            {
                                "type": "callback",
                                "value": {**base_value, "gate_action": "approve"},
                            }
                        ],
                    },
                    {
                        "tag": "button",
                        "name": "reject_button",
                        "text": {"tag": "plain_text", "content": "驳回"},
                        "type": "danger",
                        "form_action_type": "submit",
                        "behaviors": [
                            {
                                "type": "callback",
                                "value": {**base_value, "gate_action": "reject"},
                            }
                        ],
                    },
                ],
            }
        )
    if detail_url:
        elements.append(
            {
                "tag": "button",
                "text": {"tag": "plain_text", "content": "查看任务详情"},
                "type": "default",
                "behaviors": [{"type": "open_url", "default_url": detail_url}],
            }
        )

    return {
        "schema": "2.0",
        "config": {"update_multi": True, "width_mode": "fill"},
        "header": {
            "title": {"tag": "plain_text", "content": title},
            "template": "orange",
        },
        "body": {"elements": elements},
    }


def _deliver_cards(
    *,
    task_id: int,
    card: dict,
    webhook_card: dict | None,
    targets: dict,
    should_urgent: bool,
) -> None:
    credentials = targets["credentials"]
    open_ids = targets["open_ids"]
    chat_ids = targets["chat_ids"]
    urgent_mode = targets["urgent_mode"]
    thread_enabled = targets["thread_aggregation_enabled"]

    if open_ids or chat_ids:
        try:
            access_token = require_tenant_access_token(credentials=credentials)
        except Exception as exc:
            logger.error("无法发送飞书通知（任务 %s）：%s", task_id, exc)
            access_token = ""

        if access_token:
            thread_map = _load_task_thread_map(task_id) if thread_enabled else {}
            thread_dirty = False

            def deliver_one(receive_id_type: str, receive_id: str, urgent_open_ids: list[str]) -> None:
                nonlocal thread_dirty
                target_key = f"{receive_id_type}:{receive_id}"
                parent_message_id = thread_map.get(target_key, "") if thread_enabled else ""
                response_data = None
                if parent_message_id:
                    try:
                        response_data = reply_interactive_card(
                            parent_message_id,
                            card,
                            reply_in_thread=True,
                            access_token=access_token,
                            credentials=credentials,
                        )
                    except Exception as reply_exc:
                        logger.warning(
                            "任务 %s 飞书话题回复失败，降级为普通发送（%s）：%s",
                            task_id,
                            target_key,
                            reply_exc,
                        )
                if response_data is None:
                    response_data = send_interactive_card(
                        receive_id_type,
                        receive_id,
                        card,
                        access_token=access_token,
                        credentials=credentials,
                    )
                    created_id = str(response_data.get("message_id") or "").strip()
                    if thread_enabled and created_id and not parent_message_id:
                        thread_map[target_key] = created_id
                        thread_dirty = True

                sent_message_id = str(response_data.get("message_id") or "").strip()
                if should_urgent and urgent_mode != URGENT_MODE_NONE and sent_message_id and urgent_open_ids:
                    try:
                        send_urgent_notification(
                            sent_message_id,
                            urgent_open_ids,
                            urgent_type=urgent_mode,
                            access_token=access_token,
                            credentials=credentials,
                        )
                    except Exception as urgent_exc:
                        logger.warning("任务 %s 飞书加急提醒失败（%s）：%s", task_id, target_key, urgent_exc)

            for open_id in open_ids:
                try:
                    deliver_one("open_id", open_id, [open_id])
                except Exception as exc:
                    logger.exception("发送任务 %s 飞书个人通知异常（%s）：%s", task_id, open_id, exc)

            for chat_id in chat_ids:
                try:
                    deliver_one("chat_id", chat_id, open_ids)
                except Exception as exc:
                    logger.exception("发送任务 %s 飞书群聊通知异常（%s）：%s", task_id, chat_id, exc)

            if thread_dirty:
                _save_task_thread_map(task_id, thread_map)

    if targets["use_webhook"] and targets["webhook_url"]:
        try:
            send_custom_webhook_card(
                targets["webhook_url"],
                webhook_card or card,
                webhook_secret=targets["webhook_secret"],
            )
        except Exception as exc:
            logger.exception("发送任务 %s 飞书群机器人 Webhook 通知异常：%s", task_id, exc)


def _spawn_delivery(**kwargs) -> None:
    thread = threading.Thread(target=_deliver_cards, kwargs=kwargs, daemon=True)
    thread.start()


def prepare_links_with_feishu_qrcodes(
    links: list[dict] | None,
    *,
    access_token: str | None = None,
    project=None,
    credentials: dict | None = None,
) -> list[dict]:
    if not links:
        return []
    prepared: list[dict] = []
    uploaded_by_url: dict[str, str] = {}
    qr_uploaded_count = 0
    resolved_token = access_token

    for raw_link in links:
        if not isinstance(raw_link, dict):
            continue
        url = str(raw_link.get("url") or "").strip()
        if not url:
            continue
        item = dict(raw_link)
        item["url"] = url
        want_qr = bool(item.get("show_qrcode"))
        if want_qr and qr_uploaded_count < MAX_CARD_QRCODE_LINKS:
            img_key = str(item.get("img_key") or "").strip()
            if not img_key:
                cached_key = uploaded_by_url.get(url)
                if cached_key is not None:
                    img_key = cached_key
                else:
                    try:
                        if not resolved_token:
                            resolved_token = require_tenant_access_token(
                                project=project,
                                credentials=credentials,
                            )
                        png_bytes = generate_qrcode_png_bytes(url)
                        img_key = upload_feishu_image(
                            png_bytes,
                            filename="qrcode.png",
                            access_token=resolved_token,
                            project=project,
                            credentials=credentials,
                        )
                        uploaded_by_url[url] = img_key
                    except Exception as exc:
                        logger.warning(
                            "生成或上传飞书包体二维码失败，降级为文字链接（%s）：%s",
                            url,
                            exc,
                        )
                        uploaded_by_url[url] = ""
                        img_key = ""
            if img_key:
                item["img_key"] = img_key
                item["show_qrcode"] = True
                qr_uploaded_count += 1
            else:
                item["show_qrcode"] = False
        else:
            item["show_qrcode"] = False
        prepared.append(item)

    return prepared


def _is_default_task_subtitle(subtitle: str, task_id: object) -> bool:
    cleaned = str(subtitle or "").strip()
    if not cleaned or task_id in (None, ""):
        return False
    suffix = f"任务 #{task_id}"
    return cleaned == suffix or cleaned.endswith(f" · {suffix}")


def build_terminal_notification_card(
    payload: dict,
    *,
    detail_url: str = "",
    links: list[dict] | None = None,
    is_test: bool = False,
) -> dict:
    card_title = str(payload.get("card_title") or payload.get("title") or "TaskNexus 通知").strip()
    task_id = payload.get("task_id")
    raw_subtitle = str(payload.get("card_subtitle") or "").strip()
    card_subtitle = "" if _is_default_task_subtitle(raw_subtitle, task_id) else raw_subtitle
    status_tag = str(payload.get("status_tag") or "").strip()
    status_tag_color = str(payload.get("status_tag_color") or "").strip()
    icon_token = str(payload.get("icon_token") or "").strip()
    card_color = str(payload.get("card_color") or "blue").strip()
    message = str(payload.get("message") or "").strip()
    error_summary = str(payload.get("error_summary") or "").strip()
    include_detail_button = payload.get("include_detail_button", True) is not False
    is_structured = payload.get("mode") == "structured"
    structured_tags = payload.get("tags") if is_structured and isinstance(payload.get("tags"), list) else None
    structured_fields = payload.get("fields") if is_structured and isinstance(payload.get("fields"), list) else None
    extra_message = str(payload.get("extra_message") or "").strip() if is_structured else ""

    summary_parts = [part for part in (card_title, status_tag) if part]
    summary_text = " · ".join(summary_parts)
    if is_test and summary_text:
        summary_text = f"【预览】{summary_text}"

    creator_username = str(payload.get("creator_username") or "").strip()
    duration = str(payload.get("duration") or "").strip()

    footer_left_parts: list[str] = []
    if is_test:
        footer_left_parts.append("预览")
    if task_id not in (None, ""):
        footer_left_parts.append(f"#{task_id}")
    if creator_username:
        footer_left_parts.append(creator_username)
    if duration:
        footer_left_parts.append(duration)
    footer_left = " · ".join(footer_left_parts)

    return build_markdown_card(
        title=card_title,
        content=message,
        template=card_color,
        detail_url=detail_url,
        detail_button_text="查看详情",
        subtitle=card_subtitle,
        status_tag=status_tag,
        status_tag_color=status_tag_color,
        icon_token=icon_token,
        summary=summary_text,
        tags=structured_tags,
        fields=structured_fields,
        extra_content=extra_message,
        links=links if links is not None else payload.get("links") or [],
        error_summary=error_summary,
        footer_left=footer_left,
        footer_right="",
        include_detail_button=include_detail_button,
        width_mode="compact",
    )


def dispatch_task_terminal_feishu_notification(task, final_status: str) -> None:
    targets = _collect_feishu_targets(task)
    if not targets["open_ids"] and not targets["chat_ids"] and not (
        targets["use_webhook"] and targets["webhook_url"]
    ):
        return
    payload = build_task_notification_payload(task, final_status)
    detail_url = _task_detail_url(payload["task_id"], targets["credentials"])
    should_urgent = str(final_status or "").strip().upper() == "FAILED"

    def _build_and_deliver() -> None:
        raw_links = payload.get("links") or []
        prepared_links = raw_links
        if any(isinstance(item, dict) and item.get("show_qrcode") for item in raw_links):
            prepared_links = prepare_links_with_feishu_qrcodes(
                raw_links,
                credentials=targets["credentials"],
            )
        card = build_terminal_notification_card(
            payload,
            detail_url=detail_url,
            links=prepared_links,
            is_test=False,
        )
        _deliver_cards(
            task_id=payload["task_id"],
            card=card,
            webhook_card=card,
            targets=targets,
            should_urgent=should_urgent,
        )

    thread = threading.Thread(target=_build_and_deliver, daemon=True)
    thread.start()


def send_test_feishu_notification(user, project, payload: dict) -> dict:
    credentials = resolve_effective_feishu_credentials(project)
    if not credentials.get("app_id") or not credentials.get("app_secret"):
        return {
            "ok": False,
            "detail": "飞书应用凭证尚未配置，请先在飞书插件配置页完成配置。",
        }
    open_id = resolve_user_open_id(user, project=project)
    if not open_id:
        return {
            "ok": False,
            "detail": "当前账号尚未绑定飞书且未能通过邮箱匹配，请先在个人设置绑定飞书账号。",
        }
    access_token = require_tenant_access_token(credentials=credentials)
    prepared_links = prepare_links_with_feishu_qrcodes(
        payload.get("links") or [],
        access_token=access_token,
        credentials=credentials,
    )
    task_id = payload.get("task_id")
    detail_url = _task_detail_url(int(task_id), credentials) if task_id else ""
    card = build_terminal_notification_card(
        payload,
        detail_url=detail_url,
        links=prepared_links,
        is_test=True,
    )
    sent = send_interactive_card(
        "open_id",
        open_id,
        card,
        access_token=access_token,
        credentials=credentials,
    )
    return {
        "ok": True,
        "message_id": str(sent.get("message_id") or "").strip(),
        "open_id": open_id,
    }


def dispatch_manual_intervention_feishu_notification(task, failed_node_id: str) -> None:
    targets = _collect_feishu_targets(task)
    if not targets["open_ids"] and not targets["chat_ids"] and not (
        targets["use_webhook"] and targets["webhook_url"]
    ):
        return
    payload = build_manual_intervention_payload(task, failed_node_id)
    project = _task_project(task)
    detail_url = _task_detail_url(payload["task_id"], targets["credentials"])
    capabilities = get_task_node_intervention_capabilities(task, failed_node_id)
    error_summary = get_failed_node_error_summary(task, failed_node_id)

    card = build_manual_intervention_card(
        task_id=payload["task_id"],
        project_id=project.id if project is not None else None,
        backend_node_id=failed_node_id,
        title=payload["title"],
        message=payload["message"],
        card_color=payload["card_color"],
        capabilities=capabilities,
        error_summary=error_summary,
        detail_url=detail_url,
        include_interactive_actions=True,
    )
    webhook_card = build_manual_intervention_card(
        task_id=payload["task_id"],
        project_id=project.id if project is not None else None,
        backend_node_id=failed_node_id,
        title=payload["title"],
        message=payload["message"],
        card_color=payload["card_color"],
        capabilities=capabilities,
        error_summary=error_summary,
        detail_url=detail_url,
        include_interactive_actions=False,
    )
    _spawn_delivery(
        task_id=payload["task_id"],
        card=card,
        webhook_card=webhook_card,
        targets=targets,
        should_urgent=True,
    )


def dispatch_waiting_approval_feishu_notification(
    task,
    backend_node_id: str,
    title: str,
    instructions: str,
) -> None:
    targets = _collect_feishu_targets(task)
    if not targets["open_ids"] and not targets["chat_ids"] and not (
        targets["use_webhook"] and targets["webhook_url"]
    ):
        return
    project = _task_project(task)
    workflow_name = getattr(getattr(task, "workflow", None), "name", "") or "Unknown"
    task_name = getattr(task, "name", "") or f"Task #{task.id}"
    detail_url = _task_detail_url(task.id, targets["credentials"])

    card = build_waiting_approval_card(
        task_id=task.id,
        project_id=project.id if project is not None else None,
        backend_node_id=backend_node_id,
        task_name=task_name,
        workflow_name=workflow_name,
        approval_title=title,
        instructions=instructions,
        detail_url=detail_url,
        include_interactive_actions=True,
    )
    webhook_card = build_waiting_approval_card(
        task_id=task.id,
        project_id=project.id if project is not None else None,
        backend_node_id=backend_node_id,
        task_name=task_name,
        workflow_name=workflow_name,
        approval_title=title,
        instructions=instructions,
        detail_url=detail_url,
        include_interactive_actions=False,
    )
    _spawn_delivery(
        task_id=task.id,
        card=card,
        webhook_card=webhook_card,
        targets=targets,
        should_urgent=True,
    )


def build_waiting_interaction_card(
    *,
    task_id: int,
    task_name: str,
    workflow_name: str,
    node_title: str,
    summary: str,
    chat_full_url: str = "",
    detail_url: str = "",
) -> dict:
    title = f"🤖 待人工多轮对话确认：{node_title or 'AI Agent 节点'}"
    lines = [
        f"**工作流**：{workflow_name}",
        f"**任务**：{task_name} (#{task_id})",
        "**等待说明**：AI 节点已暂停等待确认，最多等待 5 分钟（超时将按节点策略自动处理）。",
    ]
    if summary:
        lines.append(f"**AI 待决策摘要**：\n{summary}")
    content = "\n".join(lines)

    elements: list[dict] = [{"tag": "markdown", "content": content}]
    buttons: list[dict] = []
    if chat_full_url:
        buttons.append(
            {
                "tag": "button",
                "text": {"tag": "plain_text", "content": "打开多轮对话确认"},
                "type": "primary",
                "behaviors": [{"type": "open_url", "default_url": chat_full_url}],
            }
        )
    if detail_url:
        buttons.append(
            {
                "tag": "button",
                "text": {"tag": "plain_text", "content": "查看任务详情"},
                "type": "default",
                "behaviors": [{"type": "open_url", "default_url": detail_url}],
            }
        )
    if buttons:
        elements.append({"tag": "hr"})
        elements.extend(buttons)

    return {
        "schema": "2.0",
        "config": {"update_multi": True, "width_mode": "fill"},
        "header": {
            "title": {"tag": "plain_text", "content": title},
            "template": "orange",
        },
        "body": {"elements": elements},
    }


def dispatch_waiting_interaction_feishu_notification(
    task,
    backend_node_id: str,
    title: str,
    summary: str,
    chat_url: str,
) -> None:
    targets = _collect_feishu_targets(task)
    if not targets["open_ids"] and not targets["chat_ids"] and not (
        targets["use_webhook"] and targets["webhook_url"]
    ):
        return
    workflow_name = getattr(getattr(task, "workflow", None), "name", "") or "Unknown"
    task_name = getattr(task, "name", "") or f"Task #{task.id}"
    credentials = targets["credentials"]
    site_url = resolve_effective_site_url(credentials)
    detail_url = _task_detail_url(task.id, credentials)
    raw_chat_url = str(chat_url or "").strip()
    if raw_chat_url.startswith(("http://", "https://")):
        chat_full_url = raw_chat_url
    elif raw_chat_url and site_url:
        chat_full_url = f"{site_url.rstrip('/')}/{raw_chat_url.lstrip('/')}"
    else:
        chat_full_url = ""

    card = build_waiting_interaction_card(
        task_id=task.id,
        task_name=task_name,
        workflow_name=workflow_name,
        node_title=title,
        summary=summary,
        chat_full_url=chat_full_url,
        detail_url=detail_url,
    )
    _spawn_delivery(
        task_id=task.id,
        card=card,
        webhook_card=card,
        targets=targets,
        should_urgent=True,
    )
