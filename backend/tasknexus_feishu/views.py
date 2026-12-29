import json
import logging

from django.contrib.auth import get_user_model
from django.http import JsonResponse
from django.utils.decorators import method_decorator
from django.views import View
from django.views.decorators.csrf import csrf_exempt
from rest_framework import permissions, status, viewsets
from rest_framework.decorators import action
from rest_framework.exceptions import PermissionDenied
from rest_framework.response import Response
from rest_framework.views import APIView
from rest_framework_simplejwt.tokens import RefreshToken

from config.permissions import check_platform_permission, check_project_permission
from plugin_system.sdk.avatars import get_user_avatar_url
from projects.models import Project, ProjectMember
from users.models import ExternalUserIdentity

from .approval_v4 import (
    create_approval_instance,
    get_approval_definition,
    get_approval_instance,
    handle_approval_status_event,
)
from .bot_events import (
    handle_bot_chat_membership_change,
    handle_bot_menu_event,
    handle_bot_p2p_entered_event,
    handle_im_message_event,
    handle_url_preview_event,
)
from .callback_security import FeishuCallbackSecurityError, parse_and_verify_http_callback
from .card_callback import dispatch_card_callback
from .config_schema import (
    PLUGIN_ID,
    build_chat_applink,
    get_feishu_project_runtime_config,
    get_feishu_runtime_credentials,
    list_long_connection_app_targets,
    normalize_domain,
    resolve_effective_feishu_credentials,
    resolve_feishu_endpoints,
)
from .gateway_client import (
    build_gateway_apps_payload,
    fetch_gateway_status,
    verify_gateway_bearer_token,
)
from .feishu_api import (
    FeishuApiError,
    build_markdown_card,
    fetch_bot_info,
    fetch_visible_feishu_chats,
    fetch_visible_feishu_users,
    resolve_open_ids_by_emails,
    send_custom_webhook_card,
    send_file_message,
    send_interactive_card,
    upload_feishu_file,
)
from .oauth import (
    FeishuOAuthError,
    FeishuOAuthService,
    bind_feishu_account,
    consume_feishu_bind_state,
    create_feishu_bind_state,
    extract_oauth_avatar_url,
    fetch_feishu_user_avatar,
    find_or_create_feishu_user,
    get_accessible_project_for_user,
    get_feishu_avatar_status,
    get_feishu_binding_status,
    list_user_feishu_bindings,
    resolve_user_open_id,
    unbind_feishu_account,
)

logger = logging.getLogger("django")
User = get_user_model()


def _resolve_optional_project(request, raw_project_id=None, permission_key: str = "project.view"):
    candidate = (
        raw_project_id
        if raw_project_id not in (None, "")
        else request.query_params.get("project_id")
    )
    if candidate in (None, ""):
        return None
    project = get_accessible_project_for_user(request.user, candidate)
    check_project_permission(request.user, project, permission_key)
    return project


def _parse_bool_flag(raw_value) -> bool:
    return str(raw_value or "").strip().lower() in {"1", "true", "yes"}


class FeishuLoginStatusView(APIView):
    permission_classes = [permissions.AllowAny]
    authentication_classes = []

    def get(self, request):
        credentials = get_feishu_runtime_credentials()
        enabled = bool(
            credentials.get("login_enabled")
            and credentials.get("app_id")
            and credentials.get("redirect_uri")
        )
        return Response({"login_enabled": enabled, "domain": credentials.get("domain", "feishu")})


class FeishuWorkerStatusView(APIView):
    permission_classes = [permissions.IsAuthenticated]

    def get(self, request):
        try:
            project = _resolve_optional_project(request)
        except (FeishuOAuthError, PermissionDenied) as exc:
            return Response({"detail": str(exc)}, status=status.HTTP_403_FORBIDDEN)
        credentials = resolve_effective_feishu_credentials(project)
        app_id = credentials.get("app_id", "")
        worker, managed_service = fetch_gateway_status(app_id=app_id)
        return Response(
            {
                "source": credentials.get("source"),
                "domain": credentials.get("domain"),
                "app_id": app_id,
                "callback_mode": credentials.get("callback_mode"),
                "worker": worker,
                "managed_service": managed_service,
            }
        )


class FeishuBoundUsersView(APIView):
    permission_classes = [permissions.IsAuthenticated]

    def get(self, request):
        try:
            project = _resolve_optional_project(request)
        except (FeishuOAuthError, PermissionDenied) as exc:
            return Response({"detail": str(exc)}, status=status.HTTP_403_FORBIDDEN)

        credentials = resolve_effective_feishu_credentials(project)
        scope = str(credentials.get("identity_scope") or "")

        identities = (
            ExternalUserIdentity.objects.select_related("user")
            .filter(provider=PLUGIN_ID, scope=scope)
            .exclude(external_id="")
        )
        if project is not None:
            member_user_ids = list(
                ProjectMember.objects.filter(project=project).values_list("user_id", flat=True)
            )
            identities = identities.filter(user_id__in=member_user_ids)
        else:
            member_user_ids = []

        bound_user_ids: set[int] = set()
        items = []
        for identity in identities:
            bound_user_ids.add(identity.user_id)
            items.append(
                {
                    "id": identity.user_id,
                    "username": identity.user.username,
                    "first_name": identity.user.first_name,
                    "feishu_name": identity.display_name,
                    "feishu_openid": identity.external_id,
                    "avatar_url": get_user_avatar_url(identity.user) or identity.avatar_url,
                    "source": "bound",
                }
            )

        if credentials.get("auto_match_email", True):
            candidate_users = (
                User.objects.filter(id__in=member_user_ids).exclude(id__in=bound_user_ids)
                if project is not None
                else User.objects.exclude(id__in=bound_user_ids).exclude(email="")
            )
            email_to_user = {}
            for candidate in candidate_users:
                normalized_email = str(candidate.email or "").strip().lower()
                if normalized_email:
                    email_to_user[normalized_email] = candidate
            if email_to_user:
                matched_map = resolve_open_ids_by_emails(
                    list(email_to_user.keys()),
                    credentials=credentials,
                )
                for email, open_id in matched_map.items():
                    candidate = email_to_user.get(email)
                    if candidate is None:
                        continue
                    items.append(
                        {
                            "id": candidate.id,
                            "username": candidate.username,
                            "first_name": candidate.first_name,
                            "feishu_name": candidate.first_name or candidate.username,
                            "feishu_openid": open_id,
                            "avatar_url": get_user_avatar_url(candidate),
                            "source": "email",
                        }
                    )

        items.sort(
            key=lambda item: (
                str(item["feishu_name"] or item["username"] or "").lower(),
                str(item["username"] or "").lower(),
                int(item["id"]),
            )
        )
        return Response(items)


class FeishuUsersView(APIView):
    permission_classes = [permissions.IsAuthenticated]

    def get(self, request):
        try:
            project = _resolve_optional_project(request)
        except (FeishuOAuthError, PermissionDenied) as exc:
            return Response({"detail": str(exc)}, status=status.HTTP_403_FORBIDDEN)
        force_refresh = _parse_bool_flag(request.query_params.get("refresh"))
        try:
            return Response(fetch_visible_feishu_users(project=project, force_refresh=force_refresh))
        except Exception as exc:
            logger.exception("拉取飞书通讯录用户失败: %s", exc)
            return Response({"configured": True, "users": [], "error": str(exc)})


class FeishuChatsView(APIView):
    permission_classes = [permissions.IsAuthenticated]

    def get(self, request):
        try:
            project = _resolve_optional_project(request)
        except (FeishuOAuthError, PermissionDenied) as exc:
            return Response({"detail": str(exc)}, status=status.HTTP_403_FORBIDDEN)
        keyword = str(request.query_params.get("keyword") or "").strip()
        force_refresh = _parse_bool_flag(request.query_params.get("refresh"))
        try:
            return Response(
                fetch_visible_feishu_chats(
                    project=project,
                    keyword=keyword,
                    force_refresh=force_refresh,
                )
            )
        except Exception as exc:
            logger.exception("拉取飞书群聊列表失败: %s", exc)
            return Response({"configured": True, "chats": [], "error": str(exc)})


class FeishuProjectDefaultsView(APIView):
    permission_classes = [permissions.IsAuthenticated]

    def get(self, request):
        raw_project_id = request.query_params.get("project_id")
        if raw_project_id in (None, ""):
            return Response({"detail": "缺少 project_id 参数。"}, status=status.HTTP_400_BAD_REQUEST)
        try:
            project = _resolve_optional_project(request, raw_project_id)
        except (FeishuOAuthError, PermissionDenied) as exc:
            return Response({"detail": str(exc)}, status=status.HTTP_403_FORBIDDEN)
        project_config = get_feishu_project_runtime_config(project)
        credentials = resolve_effective_feishu_credentials(project)
        domain = credentials.get("domain", "feishu")
        return Response(
            {
                "default_notify_enabled": project_config["default_notify_enabled"],
                "default_notify_open_ids": project_config["default_notify_open_ids"],
                "default_notify_chat_ids": project_config["default_notify_chat_ids"],
                "default_urgent_mode": project_config["default_urgent_mode"],
                "thread_aggregation_enabled": project_config["thread_aggregation_enabled"],
                "webhook_configured": bool(
                    project_config["webhook_enabled"] and project_config["webhook_url"]
                ),
                "domain": domain,
                "chat_applinks": {
                    chat_id: build_chat_applink(chat_id, domain)
                    for chat_id in project_config["default_notify_chat_ids"]
                },
            }
        )


class FeishuTestConnectionView(APIView):
    permission_classes = [permissions.IsAuthenticated]

    def post(self, request):
        raw_project_id = request.data.get("project_id")
        if raw_project_id not in (None, ""):
            try:
                project = _resolve_optional_project(request, raw_project_id, permission_key="project.edit")
            except (FeishuOAuthError, PermissionDenied) as exc:
                return Response({"detail": str(exc)}, status=status.HTTP_403_FORBIDDEN)
            saved = resolve_effective_feishu_credentials(project)
        else:
            try:
                check_platform_permission(request.user, "platform.config_edit")
            except PermissionDenied as exc:
                return Response({"detail": str(exc)}, status=status.HTTP_403_FORBIDDEN)
            saved = get_feishu_runtime_credentials()

        try:
            domain = normalize_domain(request.data.get("domain") or saved.get("domain"))
        except ValueError as exc:
            return Response({"detail": str(exc)}, status=status.HTTP_400_BAD_REQUEST)

        incoming_app_id = str(request.data.get("app_id") or "").strip() or saved.get("app_id", "")
        incoming_secret = str(request.data.get("app_secret") or "").strip()
        effective_secret = (
            incoming_secret
            if incoming_secret and not incoming_secret.endswith("***")
            else saved.get("app_secret", "")
        )
        credentials = {
            **saved,
            "domain": domain,
            "app_id": incoming_app_id,
            "app_secret": effective_secret,
            "endpoints": resolve_feishu_endpoints(domain),
        }
        try:
            bot_info = fetch_bot_info(credentials)
        except FeishuApiError as exc:
            return Response({"ok": False, "detail": str(exc)}, status=status.HTTP_400_BAD_REQUEST)
        return Response({"ok": True, "domain": domain, "bot": bot_info})


class FeishuSendTestCardView(APIView):
    permission_classes = [permissions.IsAuthenticated]

    def post(self, request):
        raw_project_id = request.data.get("project_id")
        if raw_project_id not in (None, ""):
            try:
                project = _resolve_optional_project(request, raw_project_id, permission_key="project.edit")
            except (FeishuOAuthError, PermissionDenied) as exc:
                return Response({"detail": str(exc)}, status=status.HTTP_403_FORBIDDEN)
        else:
            try:
                check_platform_permission(request.user, "platform.config_edit")
            except PermissionDenied as exc:
                return Response({"detail": str(exc)}, status=status.HTTP_403_FORBIDDEN)
            project = None

        target_type = str(request.data.get("target_type") or "self").strip().lower()
        target_id = str(request.data.get("target_id") or "").strip()
        card = build_markdown_card(
            title="✅ TaskNexus 飞书集成测试卡片",
            content=(
                f"该消息由 **{request.user.username}** 在 TaskNexus 飞书配置诊断面板发起，"
                "说明当前飞书应用凭证与消息推送链路工作正常。"
            ),
            template="green",
        )

        try:
            if target_type == "webhook":
                project_config = get_feishu_project_runtime_config(project)
                webhook_url = str(request.data.get("webhook_url") or "").strip() or project_config["webhook_url"]
                incoming_secret = str(request.data.get("webhook_secret") or "").strip()
                webhook_secret = (
                    incoming_secret
                    if incoming_secret and not incoming_secret.endswith("***")
                    else project_config["webhook_secret"]
                )
                send_custom_webhook_card(webhook_url, card, webhook_secret=webhook_secret)
                return Response({"ok": True, "message": "测试卡片已发送至自定义群机器人 Webhook"})

            if target_type == "chat_id":
                if not target_id:
                    return Response({"detail": "请提供目标群聊 chat_id。"}, status=status.HTTP_400_BAD_REQUEST)
                sent = send_interactive_card("chat_id", target_id, card, project=project)
            else:
                open_id = target_id or resolve_user_open_id(request.user, project=project)
                if not open_id:
                    return Response(
                        {"detail": "当前账号尚未绑定飞书且未能通过邮箱自动匹配，请先绑定飞书或指定目标 open_id。"},
                        status=status.HTTP_400_BAD_REQUEST,
                    )
                sent = send_interactive_card("open_id", open_id, card, project=project)
        except FeishuApiError as exc:
            return Response({"ok": False, "detail": str(exc)}, status=status.HTTP_400_BAD_REQUEST)

        return Response(
            {
                "ok": True,
                "message": "测试卡片发送成功",
                "message_id": str(sent.get("message_id") or "").strip(),
            }
        )


class FeishuUploadAndSendFileView(APIView):
    permission_classes = [permissions.IsAuthenticated]

    def post(self, request):
        try:
            project = _resolve_optional_project(request, request.data.get("project_id"))
        except (FeishuOAuthError, PermissionDenied) as exc:
            return Response({"detail": str(exc)}, status=status.HTTP_403_FORBIDDEN)

        receive_id_type = str(request.data.get("receive_id_type") or "chat_id").strip()
        receive_id = str(request.data.get("receive_id") or "").strip()
        uploaded = request.FILES.get("file")
        if uploaded is None or not receive_id:
            return Response({"detail": "请提供 file 与 receive_id。"}, status=status.HTTP_400_BAD_REQUEST)
        try:
            file_key = upload_feishu_file(uploaded.read(), uploaded.name, project=project)
            sent = send_file_message(receive_id_type, receive_id, file_key, project=project)
        except FeishuApiError as exc:
            return Response({"detail": str(exc)}, status=status.HTTP_400_BAD_REQUEST)
        return Response({"file_key": file_key, "message_id": str(sent.get("message_id") or "")})


class FeishuApprovalDefinitionView(APIView):
    permission_classes = [permissions.IsAuthenticated]

    def get(self, request, approval_code: str):
        try:
            project = _resolve_optional_project(request)
            detail = get_approval_definition(approval_code, project=project)
        except (FeishuOAuthError, PermissionDenied) as exc:
            return Response({"detail": str(exc)}, status=status.HTTP_403_FORBIDDEN)
        except FeishuApiError as exc:
            return Response({"detail": str(exc)}, status=status.HTTP_400_BAD_REQUEST)
        return Response(detail)


class FeishuApprovalInstanceView(APIView):
    permission_classes = [permissions.IsAuthenticated]

    def post(self, request):
        try:
            project = _resolve_optional_project(request, request.data.get("project_id"))
            approval_code = str(request.data.get("approval_code") or "").strip()
            open_id = str(request.data.get("open_id") or "").strip() or resolve_user_open_id(
                request.user,
                project=project,
            )
            created = create_approval_instance(
                approval_code=approval_code,
                open_id=open_id,
                form=request.data.get("form") or [],
                node_approver_open_id_list=request.data.get("node_approver_open_id_list"),
                uuid_key=str(request.data.get("uuid") or "").strip(),
                project=project,
            )
        except (FeishuOAuthError, PermissionDenied) as exc:
            return Response({"detail": str(exc)}, status=status.HTTP_403_FORBIDDEN)
        except FeishuApiError as exc:
            return Response({"detail": str(exc)}, status=status.HTTP_400_BAD_REQUEST)
        return Response(created, status=status.HTTP_201_CREATED)

    def get(self, request, instance_code: str):
        try:
            project = _resolve_optional_project(request)
            detail = get_approval_instance(instance_code, project=project)
        except (FeishuOAuthError, PermissionDenied) as exc:
            return Response({"detail": str(exc)}, status=status.HTTP_403_FORBIDDEN)
        except FeishuApiError as exc:
            return Response({"detail": str(exc)}, status=status.HTTP_400_BAD_REQUEST)
        return Response(detail)


class FeishuOAuthViewSet(viewsets.ViewSet):
    @action(detail=False, methods=["get"], url_path="login_url", permission_classes=[permissions.AllowAny])
    def login_url(self, request):
        state = str(request.query_params.get("state") or "")
        raw_project_id = request.query_params.get("project_id")
        project = None
        if raw_project_id not in (None, ""):
            if not getattr(request.user, "is_authenticated", False):
                return Response({"detail": "绑定项目飞书账号需要先登录。"}, status=status.HTTP_401_UNAUTHORIZED)
            try:
                project = get_accessible_project_for_user(request.user, raw_project_id)
            except FeishuOAuthError as exc:
                return Response({"detail": str(exc)}, status=status.HTTP_403_FORBIDDEN)
            if not state:
                state = create_feishu_bind_state(request.user.id, project.id)
        try:
            authorize_url = FeishuOAuthService(project=project).get_authorize_url(state=state)
        except FeishuOAuthError as exc:
            return Response({"detail": str(exc)}, status=status.HTTP_400_BAD_REQUEST)
        return Response({"authorize_url": authorize_url, "state": state})

    @action(detail=False, methods=["get"], url_path="qr_login_url", permission_classes=[permissions.AllowAny])
    def qr_login_url(self, request):
        state = str(request.query_params.get("state") or "")
        try:
            urls = FeishuOAuthService().get_qr_login_urls(state=state)
        except FeishuOAuthError as exc:
            return Response({"detail": str(exc)}, status=status.HTTP_400_BAD_REQUEST)
        return Response(urls)

    @action(detail=False, methods=["get"], url_path="callback", permission_classes=[permissions.AllowAny])
    def callback(self, request):
        code = str(request.query_params.get("code") or "").strip()
        if not code:
            return Response({"detail": "缺少授权码 code。"}, status=status.HTTP_400_BAD_REQUEST)

        try:
            service = FeishuOAuthService()
            token_data = service.exchange_code_for_token(code)
            access_token = token_data.get("access_token")
            if not access_token:
                return Response({"detail": "获取飞书访问令牌失败。"}, status=status.HTTP_400_BAD_REQUEST)

            user_info = service.get_user_info(access_token)
            open_id = str(user_info.get("open_id") or "").strip()
            union_id = str(user_info.get("union_id") or "").strip()
            name = str(user_info.get("name") or "").strip()
            avatar_url = extract_oauth_avatar_url(user_info)
            if not open_id:
                return Response({"detail": "获取飞书用户信息失败。"}, status=status.HTTP_400_BAD_REQUEST)

            user = find_or_create_feishu_user(
                open_id,
                union_id,
                name,
                avatar_url,
                token_data=token_data,
                domain=service.domain,
                app_id=service.app_id,
            )
            refresh = RefreshToken.for_user(user)
            return Response(
                {
                    "access": str(refresh.access_token),
                    "refresh": str(refresh),
                    "user": {
                        "id": user.id,
                        "username": user.username,
                        "feishu_name": name,
                    },
                }
            )
        except FeishuOAuthError as exc:
            return Response({"detail": str(exc)}, status=status.HTTP_400_BAD_REQUEST)
        except Exception as exc:
            logger.exception("飞书登录回调处理失败: %s", exc)
            return Response({"detail": f"飞书登录失败：{exc}"}, status=status.HTTP_500_INTERNAL_SERVER_ERROR)

    @action(detail=False, methods=["post"], permission_classes=[permissions.IsAuthenticated])
    def bind(self, request):
        code = str(request.data.get("code") or "").strip()
        state = str(request.data.get("state") or "").strip()
        raw_project_id = request.data.get("project_id")
        if not code:
            return Response({"detail": "缺少授权码 code。"}, status=status.HTTP_400_BAD_REQUEST)
        try:
            state_project_id = consume_feishu_bind_state(request.user.id, state) if state else None
            effective_project_id = state_project_id if state_project_id is not None else raw_project_id
            project = (
                get_accessible_project_for_user(request.user, effective_project_id)
                if effective_project_id not in (None, "")
                else None
            )
            identity = bind_feishu_account(request.user, code, project=project)
        except FeishuOAuthError as exc:
            return Response({"detail": str(exc)}, status=status.HTTP_400_BAD_REQUEST)
        return Response(
            {
                "message": "飞书账号绑定成功",
                "feishu_name": identity.display_name,
                "open_id": identity.external_id,
                "project_id": project.id if project is not None else None,
            }
        )

    @action(detail=False, methods=["post"], permission_classes=[permissions.IsAuthenticated])
    def unbind(self, request):
        raw_project_id = request.data.get("project_id")
        try:
            project = (
                get_accessible_project_for_user(request.user, raw_project_id)
                if raw_project_id not in (None, "")
                else None
            )
        except FeishuOAuthError as exc:
            return Response({"detail": str(exc)}, status=status.HTTP_403_FORBIDDEN)
        if not unbind_feishu_account(request.user, project=project):
            return Response({"detail": "当前尚未绑定飞书账号。"}, status=status.HTTP_400_BAD_REQUEST)
        return Response({"message": "飞书账号已解绑"})

    @action(detail=False, methods=["get"], permission_classes=[permissions.IsAuthenticated])
    def status(self, request):
        raw_project_id = request.query_params.get("project_id")
        try:
            project = (
                get_accessible_project_for_user(request.user, raw_project_id)
                if raw_project_id not in (None, "")
                else None
            )
        except FeishuOAuthError as exc:
            return Response({"detail": str(exc)}, status=status.HTTP_403_FORBIDDEN)
        return Response(get_feishu_binding_status(request.user, project=project))

    @action(detail=False, methods=["get"], permission_classes=[permissions.IsAuthenticated])
    def accounts(self, request):
        return Response(list_user_feishu_bindings(request.user))

    @action(detail=False, methods=["get"], url_path="avatar", permission_classes=[permissions.IsAuthenticated])
    def avatar(self, request):
        refresh = _parse_bool_flag(request.query_params.get("refresh"))
        status_payload = get_feishu_avatar_status(request.user)
        if not refresh:
            return Response(
                {
                    **status_payload,
                    "avatar_url": status_payload.get("preview_url", ""),
                }
            )
        try:
            fetched = fetch_feishu_user_avatar(request.user, refresh=True)
        except FeishuOAuthError as exc:
            return Response({"detail": str(exc)}, status=status.HTTP_400_BAD_REQUEST)
        return Response(
            {
                **status_payload,
                "available": True,
                "preview_url": fetched["avatar_url"],
                "avatar_url": fetched["avatar_url"],
                "feishu_name": fetched.get("feishu_name") or status_payload.get("feishu_name", ""),
                "open_id": fetched.get("open_id") or status_payload.get("open_id", ""),
            }
        )


def _dispatch_http_callback_or_event(body: dict, credentials: dict) -> dict:
    challenge = body.get("challenge")
    if challenge:
        return {"challenge": challenge}

    header = body.get("header") if isinstance(body.get("header"), dict) else {}
    event_type = str(header.get("event_type") or body.get("type") or "").strip()
    event_body = body.get("event") if isinstance(body.get("event"), dict) else body

    if event_type == "url.preview.get":
        context = event_body.get("context") if isinstance(event_body.get("context"), dict) else {}
        operator = event_body.get("operator") if isinstance(event_body.get("operator"), dict) else {}
        return handle_url_preview_event(
            url=str(context.get("url") or ""),
            operator_open_id=str(operator.get("open_id") or ""),
            credentials=credentials,
        )

    if event_type == "im.message.receive_v1":
        sender = event_body.get("sender") if isinstance(event_body.get("sender"), dict) else {}
        sender_id = sender.get("sender_id") if isinstance(sender.get("sender_id"), dict) else {}
        message = event_body.get("message") if isinstance(event_body.get("message"), dict) else {}
        handle_im_message_event(
            {
                "sender_open_id": str(sender_id.get("open_id") or ""),
                "sender_type": str(sender.get("sender_type") or ""),
                "message_id": str(message.get("message_id") or ""),
                "chat_id": str(message.get("chat_id") or ""),
                "chat_type": str(message.get("chat_type") or ""),
                "message_type": str(message.get("message_type") or ""),
                "content": str(message.get("content") or ""),
            },
            credentials=credentials,
        )
        return {"ok": True}

    if event_type == "application.bot.menu_v6":
        operator = event_body.get("operator") if isinstance(event_body.get("operator"), dict) else {}
        operator_id = operator.get("operator_id") if isinstance(operator.get("operator_id"), dict) else {}
        handle_bot_menu_event(
            {
                "event_key": str(event_body.get("event_key") or ""),
                "operator_open_id": str(operator_id.get("open_id") or ""),
            },
            credentials=credentials,
        )
        return {"ok": True}

    if event_type == "im.chat.access_event.bot_p2p_chat_entered_v1":
        operator_id = event_body.get("operator_id") if isinstance(event_body.get("operator_id"), dict) else {}
        handle_bot_p2p_entered_event(
            {
                "operator_open_id": str(operator_id.get("open_id") or ""),
                "chat_id": str(event_body.get("chat_id") or ""),
            },
            credentials=credentials,
        )
        return {"ok": True}

    if event_type in {"im.chat.member.bot.added_v1", "im.chat.member.bot.deleted_v1"}:
        handle_bot_chat_membership_change(credentials)
        return {"ok": True}

    if event_type in {
        "approval.instance.status_changed_v4",
        "approval.approval.updated_v4",
        "approval_instance",
    } or str((event_body or {}).get("type") or "") == "approval_instance":
        handle_approval_status_event(event_body, credentials=credentials)
        return {"ok": True}

    action_data = event_body.get("action") if isinstance(event_body.get("action"), dict) else {}
    value = action_data.get("value") if isinstance(action_data.get("value"), dict) else {}
    form_value = action_data.get("form_value") if isinstance(action_data.get("form_value"), dict) else {}
    operator_open_id = str(
        (event_body.get("operator") or {}).get("open_id")
        or action_data.get("open_id")
        or ""
    ).strip()
    message_id = str(
        (event_body.get("context") or {}).get("open_message_id")
        or event_body.get("open_message_id")
        or ""
    ).strip()
    chat_id = str(
        (event_body.get("context") or {}).get("open_chat_id")
        or event_body.get("open_chat_id")
        or ""
    ).strip()

    return dispatch_card_callback(
        value=value,
        operator_open_id=operator_open_id,
        message_id=message_id,
        form_value=form_value,
        input_value=str(action_data.get("input_value") or ""),
        option=str(action_data.get("option") or ""),
        options=action_data.get("options") if isinstance(action_data.get("options"), list) else [],
        checked=action_data.get("checked"),
        chat_id=chat_id,
        credentials=credentials,
    )


@method_decorator(csrf_exempt, name="dispatch")
class FeishuCardCallbackView(View):
    def post(self, request, project_id: int | None = None):
        try:
            body, credentials = parse_and_verify_http_callback(request, project_id=project_id)
        except FeishuCallbackSecurityError as exc:
            return JsonResponse({"detail": str(exc)}, status=exc.status_code)

        result = _dispatch_http_callback_or_event(body, credentials)
        return JsonResponse(result)


@method_decorator(csrf_exempt, name="dispatch")
class FeishuInternalWsAppsView(View):
    def get(self, request):
        if not verify_gateway_bearer_token(request):
            return JsonResponse({"detail": "飞书托管网关鉴权令牌无效。"}, status=401)
        return JsonResponse(build_gateway_apps_payload())


@method_decorator(csrf_exempt, name="dispatch")
class FeishuInternalWsEventView(View):
    def post(self, request):
        if not verify_gateway_bearer_token(request):
            return JsonResponse({"detail": "飞书托管网关鉴权令牌无效。"}, status=401)
        try:
            envelope = json.loads(request.body)
        except (json.JSONDecodeError, UnicodeDecodeError):
            return JsonResponse({"detail": "网关事件请求体必须是合法 JSON。"}, status=400)
        if not isinstance(envelope, dict):
            return JsonResponse({"detail": "网关事件请求体必须是 JSON 对象。"}, status=400)

        payload = envelope.get("payload")
        if not isinstance(payload, dict):
            return JsonResponse({"detail": "网关事件 payload 必须是 JSON 对象。"}, status=400)

        event_type = str(envelope.get("event_type") or "").strip()
        app_id = str(envelope.get("app_id") or request.headers.get("X-Feishu-App-Id") or "").strip()
        if event_type:
            header = payload.get("header")
            if not isinstance(header, dict) or not header.get("event_type"):
                payload = {
                    **payload,
                    "header": {
                        **(header if isinstance(header, dict) else {}),
                        "event_type": event_type,
                    },
                }

        credentials = None
        if app_id:
            for candidate in list_long_connection_app_targets():
                if candidate.get("app_id") == app_id:
                    credentials = candidate
                    break
        if credentials is None:
            credentials = resolve_effective_feishu_credentials(None)

        result = _dispatch_http_callback_or_event(payload, credentials)
        return JsonResponse(result)
