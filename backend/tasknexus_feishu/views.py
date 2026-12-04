import json
import logging

from django.http import JsonResponse
from django.utils.decorators import method_decorator
from django.views import View
from django.views.decorators.csrf import csrf_exempt
from rest_framework import permissions, status, viewsets
from rest_framework.decorators import action
from rest_framework.response import Response
from rest_framework.views import APIView
from rest_framework_simplejwt.tokens import RefreshToken

from users.models import ExternalUserIdentity

from .card_callback import dispatch_card_callback
from .config_schema import (
    PLUGIN_ID,
    get_feishu_runtime_credentials,
    get_feishu_ws_status,
)
from .feishu_api import fetch_visible_feishu_users
from .oauth import (
    FeishuOAuthError,
    FeishuOAuthService,
    bind_feishu_account,
    find_or_create_feishu_user,
    get_feishu_binding_status,
    unbind_feishu_account,
)

logger = logging.getLogger("django")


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
        return Response({"login_enabled": enabled})


class FeishuWorkerStatusView(APIView):
    permission_classes = [permissions.IsAuthenticated]

    def get(self, request):
        credentials = get_feishu_runtime_credentials()
        return Response(
            {
                "callback_mode": credentials.get("callback_mode"),
                "worker": get_feishu_ws_status(),
            }
        )


class FeishuBoundUsersView(APIView):
    permission_classes = [permissions.IsAuthenticated]

    def get(self, request):
        identities = (
            ExternalUserIdentity.objects.select_related("user")
            .filter(provider=PLUGIN_ID)
            .exclude(external_id="")
        )
        items = [
            {
                "id": identity.user_id,
                "username": identity.user.username,
                "first_name": identity.user.first_name,
                "feishu_name": identity.display_name,
                "feishu_openid": identity.external_id,
            }
            for identity in identities
        ]
        items.sort(
            key=lambda item: (
                str(item["feishu_name"] or item["username"] or "").lower(),
                str(item["username"] or "").lower(),
                int(item["id"]),
            )
        )
        return Response(items)


class FeishuOAuthViewSet(viewsets.ViewSet):
    @action(detail=False, methods=["get"], url_path="login_url", permission_classes=[permissions.AllowAny])
    def login_url(self, request):
        state = str(request.query_params.get("state") or "")
        try:
            authorize_url = FeishuOAuthService().get_authorize_url(state=state)
        except FeishuOAuthError as exc:
            return Response({"detail": str(exc)}, status=status.HTTP_400_BAD_REQUEST)
        return Response({"authorize_url": authorize_url})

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
            avatar_url = str(user_info.get("avatar_url") or "").strip()
            if not open_id:
                return Response({"detail": "获取飞书用户信息失败。"}, status=status.HTTP_400_BAD_REQUEST)

            user = find_or_create_feishu_user(open_id, union_id, name, avatar_url)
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
            return Response({"detail": f"飞书登录失败: {exc}"}, status=status.HTTP_500_INTERNAL_SERVER_ERROR)

    @action(detail=False, methods=["post"], permission_classes=[permissions.IsAuthenticated])
    def bind(self, request):
        code = str(request.data.get("code") or "").strip()
        if not code:
            return Response({"detail": "缺少授权码 code。"}, status=status.HTTP_400_BAD_REQUEST)
        try:
            identity = bind_feishu_account(request.user, code)
        except FeishuOAuthError as exc:
            return Response({"detail": str(exc)}, status=status.HTTP_400_BAD_REQUEST)
        return Response(
            {
                "message": "飞书账号绑定成功",
                "feishu_name": identity.display_name,
                "open_id": identity.external_id,
            }
        )

    @action(detail=False, methods=["post"], permission_classes=[permissions.IsAuthenticated])
    def unbind(self, request):
        if not unbind_feishu_account(request.user):
            return Response({"detail": "当前尚未绑定飞书账号。"}, status=status.HTTP_400_BAD_REQUEST)
        return Response({"message": "飞书账号已解绑"})

    @action(detail=False, methods=["get"], permission_classes=[permissions.IsAuthenticated])
    def status(self, request):
        return Response(get_feishu_binding_status(request.user))


class FeishuUsersView(APIView):
    permission_classes = [permissions.IsAuthenticated]

    def get(self, request):
        try:
            return Response(fetch_visible_feishu_users())
        except Exception as exc:
            logger.exception("拉取飞书通讯录用户失败: %s", exc)
            return Response({"users": [], "error": str(exc)})


@method_decorator(csrf_exempt, name="dispatch")
class FeishuCardCallbackView(View):
    def post(self, request):
        try:
            body = json.loads(request.body)
        except (json.JSONDecodeError, UnicodeDecodeError):
            return JsonResponse({"detail": "请求体必须是合法 JSON。"}, status=400)

        challenge = body.get("challenge")
        if challenge:
            return JsonResponse({"challenge": challenge})

        event_body = body.get("event") if isinstance(body.get("event"), dict) else body
        action_data = event_body.get("action") if isinstance(event_body.get("action"), dict) else {}
        value = action_data.get("value") if isinstance(action_data.get("value"), dict) else {}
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

        result = dispatch_card_callback(
            value=value,
            operator_open_id=operator_open_id,
            message_id=message_id,
        )
        return JsonResponse(result)
