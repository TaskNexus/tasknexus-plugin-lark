from datetime import datetime, timedelta, timezone as datetime_timezone
import logging
import secrets
from urllib.parse import urlencode

from django.contrib.auth import get_user_model
from django.core.cache import cache
import requests

from plugin_system.crypto import decrypt_secret, encrypt_secret
from plugin_system.sdk.avatars import sync_user_avatar_from_url_if_empty
from projects.models import Project, ProjectMember, ProjectPluginConfig
from time_utils.utils import now
from users.models import ExternalUserIdentity

from .config_schema import (
    DEFAULT_OAUTH_SCOPES,
    PLUGIN_ID,
    get_feishu_runtime_credentials,
    is_effective_feishu_oauth_configured,
    normalize_feishu_project_config,
    parse_project_id_from_scope,
    project_identity_scope,
    resolve_decrypted_app_secret,
    resolve_effective_feishu_credentials,
    resolve_feishu_endpoints,
)
from .feishu_api import (
    FeishuApiError,
    extract_feishu_avatar_url,
    fetch_feishu_user_profile,
    resolve_open_ids_by_emails,
)

logger = logging.getLogger("django")

OAUTH_STATE_CACHE_PREFIX = "tasknexus:feishu:oauth_state:"
OAUTH_STATE_TTL_SECONDS = 600
REFRESH_THRESHOLD = timedelta(minutes=5)


class FeishuOAuthError(Exception):
    pass


class FeishuOAuthNotBound(FeishuOAuthError, LookupError):
    pass


def _parse_iso_datetime(value) -> datetime | None:
    if not value:
        return None
    if isinstance(value, datetime):
        return value
    text = str(value).strip()
    if not text:
        return None
    try:
        parsed = datetime.fromisoformat(text.replace("Z", "+00:00"))
    except ValueError:
        return None
    if parsed.tzinfo is None:
        return parsed.replace(tzinfo=datetime_timezone.utc)
    return parsed


def _expires_at_from_seconds(seconds_value) -> datetime | None:
    if seconds_value in (None, ""):
        return None
    try:
        seconds = int(seconds_value)
    except (TypeError, ValueError):
        return None
    if seconds <= 0:
        return None
    return now() + timedelta(seconds=seconds)


def _isoformat(value) -> str:
    if value in (None, ""):
        return ""
    if hasattr(value, "isoformat"):
        return value.isoformat()
    return str(value)


def create_feishu_bind_state(user_id: int, project_id: int | None = None) -> str:
    token = secrets.token_urlsafe(24)
    state = f"feishu_bind:{token}"
    cache.set(
        f"{OAUTH_STATE_CACHE_PREFIX}{state}",
        {"user_id": int(user_id), "project_id": int(project_id) if project_id is not None else None},
        timeout=OAUTH_STATE_TTL_SECONDS,
    )
    return state


def consume_feishu_bind_state(user_id: int, state: str) -> int | None:
    if not state:
        return None
    cache_key = f"{OAUTH_STATE_CACHE_PREFIX}{state}"
    cached = cache.get(cache_key)
    cache.delete(cache_key)
    if not isinstance(cached, dict):
        return None
    if int(cached.get("user_id") or 0) != int(user_id):
        raise FeishuOAuthError("飞书绑定状态与当前登录用户不匹配，请重新发起绑定。")
    project_id = cached.get("project_id")
    return int(project_id) if project_id is not None else None


def get_accessible_projects_for_user(user):
    if getattr(user, "platform_role", "") == "OWNER" or getattr(user, "is_superuser", False):
        return Project.objects.all().order_by("name", "id")
    return Project.objects.filter(members__user=user).distinct().order_by("name", "id")


def get_accessible_project_for_user(user, raw_project_id) -> Project:
    try:
        project_id = int(raw_project_id)
    except (TypeError, ValueError) as exc:
        raise FeishuOAuthError("请指定有效的项目 ID。") from exc

    project = Project.objects.filter(pk=project_id).first()
    if project is None:
        raise FeishuOAuthError("目标项目不存在。")
    if getattr(user, "platform_role", "") == "OWNER" or getattr(user, "is_superuser", False):
        return project
    if not ProjectMember.objects.filter(project=project, user=user).exists():
        raise FeishuOAuthError("你无权访问该项目。")
    return project


class FeishuOAuthService:
    def __init__(self, project=None, credentials: dict | None = None):
        resolved = (
            credentials
            if isinstance(credentials, dict)
            else resolve_effective_feishu_credentials(project)
        )
        self.credentials = resolved
        self.domain = resolved.get("domain", "feishu")
        self.endpoints = resolved.get("endpoints") or resolve_feishu_endpoints(self.domain)
        self.app_id = resolved.get("app_id", "")
        self.app_secret = resolved.get("app_secret", "")
        self.redirect_uri = resolved.get("redirect_uri", "")
        self.oauth_scopes = resolved.get("oauth_scopes") or DEFAULT_OAUTH_SCOPES
        self.identity_scope = resolved.get("identity_scope", "")

    def get_authorize_url(self, state: str = "") -> str:
        if not self.app_id or not self.redirect_uri:
            raise FeishuOAuthError("飞书应用 App ID 或 Redirect URI 未配置。")
        params = {
            "app_id": self.app_id,
            "redirect_uri": self.redirect_uri,
            "scope": self.oauth_scopes,
        }
        if state:
            params["state"] = state
        return f"{self.endpoints['authorize_url']}?{urlencode(params)}"

    def get_qr_login_urls(self, state: str = "") -> dict[str, str]:
        if not self.app_id or not self.redirect_uri:
            raise FeishuOAuthError("飞书应用 App ID 或 Redirect URI 未配置。")
        params = {
            "client_id": self.app_id,
            "redirect_uri": self.redirect_uri,
            "response_type": "code",
            "state": state,
        }
        goto_url = f"{self.endpoints['qr_authorize_url']}?{urlencode(params)}"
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
        return self._post_token(payload)

    def refresh_access_token(self, refresh_token: str) -> dict:
        if not self.app_id or not self.app_secret:
            raise FeishuOAuthError("飞书应用凭证未配置。")
        if not refresh_token:
            raise FeishuOAuthError("缺少飞书 Refresh Token，请重新授权绑定。")
        payload = {
            "grant_type": "refresh_token",
            "client_id": self.app_id,
            "client_secret": self.app_secret,
            "refresh_token": refresh_token,
        }
        return self._post_token(payload)

    def _post_token(self, payload: dict) -> dict:
        response = requests.post(
            self.endpoints["token_url"],
            json=payload,
            headers={"Content-Type": "application/json; charset=utf-8"},
            timeout=10,
        )
        data = response.json()
        if "error" in data or data.get("code", 0) != 0:
            error_message = (
                data.get("error_description")
                or data.get("message")
                or data.get("msg")
                or "未知错误"
            )
            raise FeishuOAuthError(f"换取飞书访问令牌失败：{error_message}")
        return data if "access_token" in data else data.get("data", {})

    def get_user_info(self, access_token: str) -> dict:
        response = requests.get(
            self.endpoints["user_info_url"],
            headers={"Authorization": f"Bearer {access_token}"},
            timeout=10,
        )
        data = response.json()
        if response.status_code != 200 or data.get("code") != 0:
            error_message = data.get("message") or data.get("msg") or "未知错误"
            raise FeishuOAuthError(f"获取飞书用户信息失败：{error_message}")
        return data.get("data", {})


def _build_token_extra(
    token_data: dict | None,
    *,
    existing_extra: dict | None = None,
    domain: str = "feishu",
    app_id: str = "",
    default_scope: str = "",
) -> dict:
    next_extra = dict(existing_extra or {})
    next_extra["domain"] = domain
    if app_id:
        next_extra["app_id"] = app_id
    if not isinstance(token_data, dict):
        return next_extra

    access_token = str(token_data.get("access_token") or "").strip()
    refresh_token = str(token_data.get("refresh_token") or "").strip()
    if access_token:
        next_extra["access_token_encrypted"] = encrypt_secret(access_token)
    if refresh_token:
        next_extra["refresh_token_encrypted"] = encrypt_secret(refresh_token)

    token_type = str(token_data.get("token_type") or next_extra.get("token_type") or "Bearer").strip()
    token_scope = str(token_data.get("scope") or next_extra.get("scope") or default_scope).strip()
    expires_at = _expires_at_from_seconds(token_data.get("expires_in"))
    refresh_expires_at = _expires_at_from_seconds(token_data.get("refresh_token_expires_in"))
    next_extra["token_type"] = token_type
    next_extra["scope"] = token_scope
    if expires_at is not None:
        next_extra["expires_at"] = _isoformat(expires_at)
    if refresh_expires_at is not None:
        next_extra["refresh_expires_at"] = _isoformat(refresh_expires_at)
    return next_extra


def extract_oauth_avatar_url(user_info: dict) -> str:
    if not isinstance(user_info, dict):
        return ""
    for key in ("avatar_big", "avatar_middle", "avatar_url", "avatar_thumb"):
        value = str(user_info.get(key) or "").strip()
        if value:
            return value
    return extract_feishu_avatar_url(user_info.get("avatar"))


def find_or_create_feishu_user(
    open_id: str,
    union_id: str = "",
    name: str = "",
    avatar_url: str = "",
    token_data: dict | None = None,
    domain: str = "feishu",
    app_id: str = "",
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
        .filter(provider=PLUGIN_ID, scope="", external_id=normalized_open_id)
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

    existing_identity = ExternalUserIdentity.objects.filter(
        user=user,
        provider=PLUGIN_ID,
        scope="",
    ).first()
    existing_extra = (
        existing_identity.extra
        if existing_identity is not None and isinstance(existing_identity.extra, dict)
        else {}
    )
    extra = _build_token_extra(
        token_data,
        existing_extra=existing_extra,
        domain=domain,
        app_id=app_id,
    )
    ExternalUserIdentity.objects.update_or_create(
        user=user,
        provider=PLUGIN_ID,
        scope="",
        defaults={
            "external_id": normalized_open_id,
            "union_id": normalized_union_id,
            "display_name": normalized_name,
            "avatar_url": normalized_avatar,
            "extra": extra,
        },
    )
    sync_user_avatar_from_url_if_empty(user, normalized_avatar, source=PLUGIN_ID)
    return user


def bind_feishu_account(
    user,
    code: str,
    *,
    project=None,
) -> ExternalUserIdentity:
    service = FeishuOAuthService(project=project)
    token_data = service.exchange_code_for_token(code)
    access_token = str(token_data.get("access_token") or "").strip()
    if not access_token:
        raise FeishuOAuthError("获取飞书访问令牌失败。")

    user_info = service.get_user_info(access_token)
    open_id = str(user_info.get("open_id") or "").strip()
    union_id = str(user_info.get("union_id") or "").strip()
    name = str(user_info.get("name") or "").strip()
    avatar_url = extract_oauth_avatar_url(user_info)
    if not open_id:
        raise FeishuOAuthError("获取飞书用户 open_id 失败。")

    scope = service.identity_scope
    conflict = (
        ExternalUserIdentity.objects.filter(
            provider=PLUGIN_ID,
            scope=scope,
            external_id=open_id,
        )
        .exclude(user_id=user.id)
        .first()
    )
    if conflict is not None:
        raise FeishuOAuthError("该飞书账号已绑定其他用户。")

    existing = ExternalUserIdentity.objects.filter(
        user=user,
        provider=PLUGIN_ID,
        scope=scope,
    ).first()
    existing_extra = existing.extra if existing is not None and isinstance(existing.extra, dict) else {}
    extra = _build_token_extra(
        token_data,
        existing_extra=existing_extra,
        domain=service.domain,
        app_id=service.app_id,
        default_scope=service.oauth_scopes,
    )
    identity, _ = ExternalUserIdentity.objects.update_or_create(
        user=user,
        provider=PLUGIN_ID,
        scope=scope,
        defaults={
            "external_id": open_id,
            "union_id": union_id,
            "display_name": name,
            "avatar_url": avatar_url,
            "extra": extra,
        },
    )
    sync_user_avatar_from_url_if_empty(user, avatar_url, source=PLUGIN_ID)
    return identity


def unbind_feishu_account(user, *, project=None) -> bool:
    credentials = resolve_effective_feishu_credentials(project)
    scope = credentials.get("identity_scope", "")
    deleted_count, _ = ExternalUserIdentity.objects.filter(
        user=user,
        provider=PLUGIN_ID,
        scope=scope,
    ).delete()
    return deleted_count > 0


def _resolve_identity_for_user(user, project=None) -> tuple[ExternalUserIdentity | None, dict]:
    credentials = resolve_effective_feishu_credentials(project)
    scope = credentials.get("identity_scope", "")
    identity = (
        ExternalUserIdentity.objects.filter(
            user=user,
            provider=PLUGIN_ID,
            scope=scope,
        )
        .exclude(external_id="")
        .first()
    )
    return identity, credentials


def serialize_feishu_binding(
    identity: ExternalUserIdentity | None,
    *,
    project: Project | None = None,
    configured: bool | None = None,
    domain: str = "feishu",
    app_id: str = "",
) -> dict:
    base_payload: dict = {}
    if project is not None:
        base_payload["project_id"] = project.id
        base_payload["project_name"] = project.name
    if configured is not None:
        base_payload["configured"] = configured
    if domain:
        base_payload["domain"] = domain
    if app_id:
        base_payload["app_id"] = app_id

    if identity is None:
        return {**base_payload, "bound": False}

    extra = identity.extra if isinstance(identity.extra, dict) else {}
    return {
        **base_payload,
        "bound": True,
        "open_id": identity.external_id,
        "union_id": identity.union_id,
        "feishu_name": identity.display_name,
        "feishu_avatar_url": identity.avatar_url,
        "scope": str(extra.get("scope") or ""),
        "expires_at": extra.get("expires_at") or None,
        "has_refresh_token": bool(extra.get("refresh_token_encrypted")),
        "updated_at": identity.updated_at.isoformat() if identity.updated_at else None,
    }


def get_feishu_binding_status(user, *, project=None) -> dict:
    identity, credentials = _resolve_identity_for_user(user, project=project)
    configured = is_effective_feishu_oauth_configured(project)
    return serialize_feishu_binding(
        identity,
        configured=configured,
        domain=credentials.get("domain", "feishu"),
        app_id=credentials.get("app_id", ""),
    )


def is_user_feishu_bound(user, project=None) -> bool:
    if user is None:
        return False
    identity, _ = _resolve_identity_for_user(user, project=project)
    return identity is not None


def get_feishu_user_credentials(user, project=None) -> dict:
    identity, credentials = _resolve_identity_for_user(user, project=project)
    if identity is None:
        raise FeishuOAuthNotBound("当前用户尚未绑定飞书账号。")

    extra = dict(identity.extra) if isinstance(identity.extra, dict) else {}
    access_token = decrypt_secret(str(extra.get("access_token_encrypted") or ""))
    refresh_token = decrypt_secret(str(extra.get("refresh_token_encrypted") or ""))
    expires_at = _parse_iso_datetime(extra.get("expires_at"))

    should_refresh = bool(
        refresh_token
        and (not access_token or (expires_at is not None and expires_at <= now() + REFRESH_THRESHOLD))
    )
    if should_refresh:
        service = FeishuOAuthService(credentials=credentials)
        token_data = service.refresh_access_token(refresh_token)
        new_access_token = str(token_data.get("access_token") or "").strip()
        if not new_access_token:
            raise FeishuOAuthError("飞书刷新令牌响应缺少 access_token。")
        extra = _build_token_extra(
            token_data,
            existing_extra=extra,
            domain=service.domain,
            app_id=service.app_id,
            default_scope=service.oauth_scopes,
        )
        extra["last_refreshed_at"] = now().isoformat()
        identity.extra = extra
        identity.save(update_fields=["extra", "updated_at"])
        access_token = new_access_token
        expires_at = _parse_iso_datetime(extra.get("expires_at"))

    return {
        "open_id": identity.external_id,
        "union_id": identity.union_id,
        "name": identity.display_name,
        "access_token": access_token,
        "token_type": str(extra.get("token_type") or "Bearer"),
        "scope": str(extra.get("scope") or ""),
        "expires_at": expires_at,
        "domain": str(extra.get("domain") or credentials.get("domain") or "feishu"),
        "open_base_url": credentials["endpoints"]["open_base_url"],
        "identity": identity,
    }


def build_feishu_auth_environment(user, project=None) -> dict[str, str]:
    info = get_feishu_user_credentials(user, project=project)
    return {
        "AUTH_FEISHU_OPEN_ID": str(info.get("open_id") or ""),
        "AUTH_FEISHU_UNION_ID": str(info.get("union_id") or ""),
        "AUTH_FEISHU_NAME": str(info.get("name") or ""),
        "AUTH_FEISHU_ACCESS_TOKEN": str(info.get("access_token") or ""),
        "AUTH_FEISHU_TOKEN_TYPE": str(info.get("token_type") or "Bearer"),
        "AUTH_FEISHU_SCOPE": str(info.get("scope") or ""),
        "AUTH_FEISHU_EXPIRES_AT": _isoformat(info.get("expires_at")),
        "AUTH_FEISHU_DOMAIN": str(info.get("domain") or "feishu"),
        "FEISHU_BASE_URL": str(info.get("open_base_url") or "https://open.feishu.cn/open-apis"),
    }


def resolve_user_open_id(user, *, project=None) -> str:
    if user is None:
        return ""
    identity, credentials = _resolve_identity_for_user(user, project=project)
    if identity is not None and identity.external_id:
        return str(identity.external_id).strip()
    email = str(getattr(user, "email", "") or "").strip().lower()
    if email and credentials.get("auto_match_email", True):
        matched = resolve_open_ids_by_emails([email], credentials=credentials)
        return str(matched.get(email) or "").strip()
    return ""


def find_platform_user_by_open_id(open_id: str, *, project=None, credentials: dict | None = None):
    normalized_open_id = str(open_id or "").strip()
    if not normalized_open_id:
        return None
    resolved = credentials if isinstance(credentials, dict) else resolve_effective_feishu_credentials(project)
    scope = str(resolved.get("identity_scope") or "")
    identity = (
        ExternalUserIdentity.objects.select_related("user")
        .filter(provider=PLUGIN_ID, scope=scope, external_id=normalized_open_id)
        .first()
    )
    if identity is None and scope:
        identity = (
            ExternalUserIdentity.objects.select_related("user")
            .filter(provider=PLUGIN_ID, scope="", external_id=normalized_open_id)
            .first()
        )
    if identity is None:
        identity = (
            ExternalUserIdentity.objects.select_related("user")
            .filter(provider=PLUGIN_ID, external_id=normalized_open_id)
            .first()
        )
    return identity.user if identity is not None else None


def list_user_feishu_bindings(user) -> dict:
    global_credentials = get_feishu_runtime_credentials()
    global_identity = (
        ExternalUserIdentity.objects.filter(user=user, provider=PLUGIN_ID, scope="")
        .exclude(external_id="")
        .first()
    )
    global_configured = bool(
        global_credentials["app_id"]
        and global_credentials["app_secret"]
        and global_credentials["redirect_uri"]
    )
    global_binding = serialize_feishu_binding(
        global_identity,
        configured=global_configured,
        domain=global_credentials["domain"],
        app_id=global_credentials["app_id"],
    )

    projects = list(get_accessible_projects_for_user(user))
    project_bindings = []
    if projects:
        project_ids = [project.id for project in projects]
        configs = {
            record.project_id: record
            for record in ProjectPluginConfig.objects.filter(
                project_id__in=project_ids,
                plugin_id=PLUGIN_ID,
            )
        }
        identities_by_project: dict[int, ExternalUserIdentity] = {}
        for identity in ExternalUserIdentity.objects.filter(user=user, provider=PLUGIN_ID).exclude(scope=""):
            parsed_id = parse_project_id_from_scope(identity.scope)
            if parsed_id is not None:
                identities_by_project[parsed_id] = identity

        for project in projects:
            record = configs.get(project.id)
            project_config = normalize_feishu_project_config(record.config if record is not None else {})
            if not project_config["override_credentials"]:
                continue
            raw_secrets = record.secrets if record is not None and isinstance(record.secrets, dict) else {}
            app_id = project_config["app_id"]
            if app_id and app_id == global_credentials["app_id"]:
                continue
            app_secret = resolve_decrypted_app_secret(raw_secrets)
            redirect_uri = project_config["redirect_uri"] or global_credentials["redirect_uri"]
            configured = bool(app_id and app_secret and redirect_uri)
            identity = identities_by_project.get(project.id)
            if not configured and identity is None:
                continue
            project_bindings.append(
                serialize_feishu_binding(
                    identity,
                    project=project,
                    configured=configured,
                    domain=project_config["domain"],
                    app_id=app_id,
                )
            )

    return {
        "global": global_binding,
        "projects": project_bindings,
    }


def _find_user_feishu_identity(user) -> tuple[ExternalUserIdentity | None, dict]:
    global_credentials = get_feishu_runtime_credentials()
    global_identity = (
        ExternalUserIdentity.objects.filter(user=user, provider=PLUGIN_ID, scope="")
        .exclude(external_id="")
        .first()
    )
    if global_identity is not None:
        return global_identity, global_credentials

    scoped_identity = (
        ExternalUserIdentity.objects.filter(user=user, provider=PLUGIN_ID)
        .exclude(external_id="")
        .order_by("id")
        .first()
    )
    if scoped_identity is not None:
        project_id = parse_project_id_from_scope(scoped_identity.scope)
        credentials = (
            resolve_effective_feishu_credentials(project_id)
            if project_id is not None
            else global_credentials
        )
        return scoped_identity, credentials

    return None, global_credentials


def get_feishu_avatar_status(user) -> dict:
    identity, credentials = _find_user_feishu_identity(user)
    configured = bool(credentials.get("app_id") and credentials.get("app_secret"))
    if identity is not None:
        return {
            "available": True,
            "bound": True,
            "configured": configured or bool(identity.avatar_url),
            "preview_url": str(identity.avatar_url or "").strip(),
            "feishu_name": str(identity.display_name or "").strip(),
            "open_id": str(identity.external_id or "").strip(),
            "reason": "",
        }

    if not configured:
        return {
            "available": False,
            "bound": False,
            "configured": False,
            "preview_url": "",
            "feishu_name": "",
            "open_id": "",
            "reason": "飞书应用尚未配置",
        }

    open_id = resolve_user_open_id(user)
    if open_id:
        return {
            "available": True,
            "bound": False,
            "configured": True,
            "preview_url": "",
            "feishu_name": "",
            "open_id": open_id,
            "reason": "",
        }

    return {
        "available": False,
        "bound": False,
        "configured": True,
        "preview_url": "",
        "feishu_name": "",
        "open_id": "",
        "reason": "请先绑定飞书账号",
    }


def fetch_feishu_user_avatar(user, *, refresh: bool = True) -> dict:
    identity, credentials = _find_user_feishu_identity(user)
    project_id = parse_project_id_from_scope(identity.scope) if identity is not None else None
    stored_avatar = str(identity.avatar_url or "").strip() if identity is not None else ""
    avatar_url = ""
    feishu_name = str(identity.display_name or "").strip() if identity is not None else ""
    open_id = str(identity.external_id or "").strip() if identity is not None else ""

    if not refresh and stored_avatar:
        return {
            "avatar_url": stored_avatar,
            "feishu_name": feishu_name,
            "open_id": open_id,
            "source": "cached",
        }

    if identity is not None:
        try:
            token_info = get_feishu_user_credentials(user, project=project_id)
            access_token = str(token_info.get("access_token") or "").strip()
            if access_token:
                user_info = FeishuOAuthService(credentials=credentials).get_user_info(access_token)
                avatar_url = extract_oauth_avatar_url(user_info)
                fetched_name = str(user_info.get("name") or "").strip()
                if fetched_name:
                    feishu_name = fetched_name
        except Exception as exc:
            logger.info("通过飞书 OAuth 刷新头像失败，尝试回退通讯录接口: %s", exc)

    if not avatar_url:
        target_open_id = open_id or resolve_user_open_id(user, project=project_id)
        if target_open_id:
            open_id = target_open_id
            try:
                profile = fetch_feishu_user_profile(target_open_id, credentials=credentials)
                avatar_url = str(profile.get("avatar_url") or "").strip()
                if profile.get("name"):
                    feishu_name = str(profile["name"]).strip()
            except FeishuApiError as exc:
                logger.info("通过飞书通讯录获取头像失败: %s", exc)

    if avatar_url and identity is not None:
        update_fields = []
        if identity.avatar_url != avatar_url:
            identity.avatar_url = avatar_url
            update_fields.append("avatar_url")
        if feishu_name and identity.display_name != feishu_name:
            identity.display_name = feishu_name
            update_fields.append("display_name")
        if update_fields:
            update_fields.append("updated_at")
            identity.save(update_fields=update_fields)

    if not avatar_url and stored_avatar:
        avatar_url = stored_avatar

    if not avatar_url:
        if identity is None and not open_id:
            raise FeishuOAuthError("当前账号尚未绑定飞书账号，请先前往第三方账号页完成绑定。")
        raise FeishuOAuthError("未能获取到飞书头像，请确认飞书账号已设置头像或重新授权绑定。")

    return {
        "avatar_url": avatar_url,
        "feishu_name": feishu_name,
        "open_id": open_id,
        "source": "feishu",
    }
