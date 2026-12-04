import logging
from urllib.parse import urlencode

from django.contrib.auth import get_user_model
import requests

from users.models import ExternalUserIdentity

from .config_schema import PLUGIN_ID, get_feishu_runtime_credentials

logger = logging.getLogger("django")


class FeishuOAuthError(Exception):
    pass


class FeishuOAuthService:
    AUTHORIZE_URL = "https://accounts.feishu.cn/open-apis/authen/v1/authorize"
    QR_AUTHORIZE_URL = "https://passport.feishu.cn/suite/passport/oauth/authorize"
    TOKEN_URL = "https://open.feishu.cn/open-apis/authen/v2/oauth/token"
    USER_INFO_URL = "https://open.feishu.cn/open-apis/authen/v1/user_info"

    def __init__(self):
        credentials = get_feishu_runtime_credentials()
        self.app_id = credentials["app_id"]
        self.app_secret = credentials["app_secret"]
        self.redirect_uri = credentials["redirect_uri"]

    def get_authorize_url(self, state: str = "") -> str:
        if not self.app_id or not self.redirect_uri:
            raise FeishuOAuthError("飞书应用 App ID 或 Redirect URI 未配置。")
        params = {
            "app_id": self.app_id,
            "redirect_uri": self.redirect_uri,
            "scope": "contact:user.base:readonly",
        }
        if state:
            params["state"] = state
        return f"{self.AUTHORIZE_URL}?{urlencode(params)}"

    def get_qr_login_urls(self, state: str = "") -> dict[str, str]:
        if not self.app_id or not self.redirect_uri:
            raise FeishuOAuthError("飞书应用 App ID 或 Redirect URI 未配置。")
        params = {
            "client_id": self.app_id,
            "redirect_uri": self.redirect_uri,
            "response_type": "code",
            "state": state,
        }
        goto_url = f"{self.QR_AUTHORIZE_URL}?{urlencode(params)}"
        return {
            "goto_url": goto_url,
            "redirect_url_with_code": f"{goto_url}&tmp_code={{tmp_code}}",
        }

    def exchange_code_for_token(self, code: str) -> dict:
        if not self.app_id or not self.app_secret:
            raise FeishuOAuthError("飞书应用凭证未配置。")
        payload = {
            "grant_type": "authorization_code",
            "client_id": self.app_id,
            "client_secret": self.app_secret,
            "code": code,
            "redirect_uri": self.redirect_uri,
        }
        response = requests.post(
            self.TOKEN_URL,
            json=payload,
            headers={"Content-Type": "application/json; charset=utf-8"},
            timeout=10,
        )
        data = response.json()
        if "error" in data or data.get("code", 0) != 0:
            error_message = data.get("error_description") or data.get("message") or "未知错误"
            raise FeishuOAuthError(f"换取飞书访问令牌失败: {error_message}")
        return data if "access_token" in data else data.get("data", {})

    def get_user_info(self, access_token: str) -> dict:
        response = requests.get(
            self.USER_INFO_URL,
            headers={"Authorization": f"Bearer {access_token}"},
            timeout=10,
        )
        data = response.json()
        if response.status_code != 200 or data.get("code") != 0:
            error_message = data.get("message") or "未知错误"
            raise FeishuOAuthError(f"获取飞书用户信息失败: {error_message}")
        return data.get("data", {})


def find_or_create_feishu_user(
    open_id: str,
    union_id: str = "",
    name: str = "",
    avatar_url: str = "",
):
    User = get_user_model()
    normalized_open_id = str(open_id or "").strip()
    normalized_union_id = str(union_id or "").strip()
    normalized_name = str(name or "").strip()
    normalized_avatar = str(avatar_url or "").strip()

    if not normalized_open_id:
        raise FeishuOAuthError("获取飞书用户 open_id 失败。")

    identity = (
        ExternalUserIdentity.objects.select_related("user")
        .filter(provider=PLUGIN_ID, external_id=normalized_open_id)
        .first()
    )
    if identity is None and normalized_union_id:
        identity = (
            ExternalUserIdentity.objects.select_related("user")
            .filter(union_id=normalized_union_id)
            .order_by("id")
            .first()
        )

    user = identity.user if identity is not None else None
    if user is None:
        base_username = normalized_name if normalized_name else f"feishu_{normalized_open_id[:8]}"
        username = base_username
        counter = 1
        while User.objects.filter(username=username).exists():
            username = f"{base_username}_{counter}"
            counter += 1
        user = User.objects.create(
            username=username,
            first_name=normalized_name,
        )
    elif normalized_name and user.first_name != normalized_name:
        user.first_name = normalized_name
        user.save(update_fields=["first_name"])

    ExternalUserIdentity.objects.update_or_create(
        user=user,
        provider=PLUGIN_ID,
        defaults={
            "external_id": normalized_open_id,
            "union_id": normalized_union_id,
            "display_name": normalized_name,
            "avatar_url": normalized_avatar,
        },
    )
    return user


def bind_feishu_account(user, code: str) -> ExternalUserIdentity:
    service = FeishuOAuthService()
    token_data = service.exchange_code_for_token(code)
    access_token = token_data.get("access_token")
    if not access_token:
        raise FeishuOAuthError("获取飞书访问令牌失败。")

    user_info = service.get_user_info(access_token)
    open_id = str(user_info.get("open_id") or "").strip()
    union_id = str(user_info.get("union_id") or "").strip()
    name = str(user_info.get("name") or "").strip()
    avatar_url = str(user_info.get("avatar_url") or "").strip()
    if not open_id:
        raise FeishuOAuthError("获取飞书用户 open_id 失败。")

    conflict = (
        ExternalUserIdentity.objects.filter(provider=PLUGIN_ID, external_id=open_id)
        .exclude(user_id=user.id)
        .first()
    )
    if conflict is not None:
        raise FeishuOAuthError("该飞书账号已绑定其他用户。")

    identity, _ = ExternalUserIdentity.objects.update_or_create(
        user=user,
        provider=PLUGIN_ID,
        defaults={
            "external_id": open_id,
            "union_id": union_id,
            "display_name": name,
            "avatar_url": avatar_url,
        },
    )
    return identity


def unbind_feishu_account(user) -> bool:
    deleted_count, _ = ExternalUserIdentity.objects.filter(
        user=user,
        provider=PLUGIN_ID,
    ).delete()
    return deleted_count > 0


def get_feishu_binding_status(user) -> dict:
    identity = ExternalUserIdentity.objects.filter(
        user=user,
        provider=PLUGIN_ID,
    ).exclude(external_id="").first()
    if identity is None:
        return {"bound": False}
    return {
        "bound": True,
        "open_id": identity.external_id,
        "feishu_name": identity.display_name,
        "feishu_avatar_url": identity.avatar_url,
        "updated_at": identity.updated_at.isoformat() if identity.updated_at else None,
    }
