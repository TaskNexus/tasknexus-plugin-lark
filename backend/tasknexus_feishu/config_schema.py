import time
from urllib.parse import urlparse

from django.core.cache import cache

from plugin_system.base import PluginGlobalConfigHandler, ProjectPluginConfigHandler
from plugin_system.crypto import decrypt_secret, encrypt_secret

PLUGIN_ID = "feishu"
DOMAIN_FEISHU = "feishu"
DOMAIN_LARK = "lark"
VALID_DOMAINS = {DOMAIN_FEISHU, DOMAIN_LARK}

CALLBACK_MODE_LONG_CONNECTION = "long_connection"
CALLBACK_MODE_HTTP = "http"
VALID_CALLBACK_MODES = {CALLBACK_MODE_LONG_CONNECTION, CALLBACK_MODE_HTTP}

URGENT_MODE_NONE = "none"
URGENT_MODE_APP = "app"
URGENT_MODE_SMS = "sms"
URGENT_MODE_PHONE = "phone"
VALID_URGENT_MODES = {URGENT_MODE_NONE, URGENT_MODE_APP, URGENT_MODE_SMS, URGENT_MODE_PHONE}

DEFAULT_OAUTH_SCOPES = "contact:user.base:readonly offline_access"

CONFIG_VERSION_CACHE_KEY = "tasknexus:feishu:config_version"
WS_STATUS_CACHE_KEY = "tasknexus:feishu:ws_status"
WS_STATUS_APP_CACHE_PREFIX = "tasknexus:feishu:ws_status:app:"
WS_STATUS_TTL_SECONDS = 120

PROJECT_SCOPE_PREFIX = "project:"


def project_identity_scope(project_id: int) -> str:
    return f"{PROJECT_SCOPE_PREFIX}{int(project_id)}"


def parse_project_id_from_scope(scope: str) -> int | None:
    text = str(scope or "").strip()
    if not text.startswith(PROJECT_SCOPE_PREFIX):
        return None
    raw_id = text[len(PROJECT_SCOPE_PREFIX):]
    if not raw_id.isdigit():
        return None
    return int(raw_id)


def normalize_domain(raw_domain: object) -> str:
    domain = str(raw_domain or DOMAIN_FEISHU).strip().lower()
    if domain not in VALID_DOMAINS:
        raise ValueError(f"domain 不合法，仅支持 {', '.join(sorted(VALID_DOMAINS))}。")
    return domain


def resolve_feishu_endpoints(domain: str = DOMAIN_FEISHU) -> dict[str, str]:
    normalized = DOMAIN_LARK if str(domain or "").strip().lower() == DOMAIN_LARK else DOMAIN_FEISHU
    if normalized == DOMAIN_LARK:
        return {
            "domain": DOMAIN_LARK,
            "ws_domain": "https://open.larksuite.com",
            "open_base_url": "https://open.larksuite.com/open-apis",
            "authorize_url": "https://accounts.larksuite.com/open-apis/authen/v1/authorize",
            "qr_authorize_url": "https://passport.larksuite.com/suite/passport/oauth/authorize",
            "token_url": "https://open.larksuite.com/open-apis/authen/v2/oauth/token",
            "user_info_url": "https://open.larksuite.com/open-apis/authen/v1/user_info",
            "applink_host": "applink.larksuite.com",
        }
    return {
        "domain": DOMAIN_FEISHU,
        "ws_domain": "https://open.feishu.cn",
        "open_base_url": "https://open.feishu.cn/open-apis",
        "authorize_url": "https://accounts.feishu.cn/open-apis/authen/v1/authorize",
        "qr_authorize_url": "https://passport.feishu.cn/suite/passport/oauth/authorize",
        "token_url": "https://open.feishu.cn/open-apis/authen/v2/oauth/token",
        "user_info_url": "https://open.feishu.cn/open-apis/authen/v1/user_info",
        "applink_host": "applink.feishu.cn",
    }


def build_chat_applink(chat_id: str, domain: str = DOMAIN_FEISHU) -> str:
    normalized_chat_id = str(chat_id or "").strip()
    if not normalized_chat_id:
        return ""
    host = resolve_feishu_endpoints(domain)["applink_host"]
    return f"https://{host}/client/chat/open?openChatId={normalized_chat_id}"


def mask_secret(secret: str) -> str:
    if not secret:
        return ""
    return f"{secret[:6]}***" if len(secret) > 6 else "***"


def _normalize_http_url(raw_value: object, field_name: str, strip_trailing_slash: bool = False) -> str:
    value = str(raw_value or "").strip()
    if strip_trailing_slash:
        value = value.rstrip("/")
    if value and not (value.startswith("http://") or value.startswith("https://")):
        raise ValueError(f"{field_name} 必须以 http:// 或 https:// 开头。")
    return value


def _normalize_string_list(raw_value: object) -> list[str]:
    if not isinstance(raw_value, list):
        return []
    result: list[str] = []
    seen: set[str] = set()
    for item in raw_value:
        cleaned = str(item or "").strip()
        if cleaned and cleaned not in seen:
            seen.add(cleaned)
            result.append(cleaned)
    return result


def _normalize_oauth_scopes(raw_value: object) -> str:
    if raw_value is None:
        return DEFAULT_OAUTH_SCOPES
    return " ".join(str(raw_value).split())


def _normalize_callback_mode(raw_value: object) -> str:
    mode = str(raw_value or CALLBACK_MODE_LONG_CONNECTION).strip().lower()
    if mode not in VALID_CALLBACK_MODES:
        raise ValueError(
            f"callback_mode 不合法，仅支持 {', '.join(sorted(VALID_CALLBACK_MODES))}。"
        )
    return mode


def _normalize_urgent_mode(raw_value: object) -> str:
    mode = str(raw_value or URGENT_MODE_NONE).strip().lower()
    if mode not in VALID_URGENT_MODES:
        raise ValueError(
            f"default_urgent_mode 不合法，仅支持 {', '.join(sorted(VALID_URGENT_MODES))}。"
        )
    return mode


def _apply_secret_update(
    raw_config: dict,
    next_secrets: dict,
    *,
    plain_key: str,
    encrypted_key: str,
    clear_key: str,
    keep_key: str,
) -> None:
    if raw_config.get(clear_key):
        next_secrets.pop(encrypted_key, None)
        return
    if plain_key not in raw_config:
        return
    incoming = str(raw_config.get(plain_key) or "").strip()
    if incoming and not incoming.endswith("***"):
        next_secrets[encrypted_key] = encrypt_secret(incoming)
    elif not incoming and not raw_config.get(keep_key, True):
        next_secrets.pop(encrypted_key, None)


def resolve_decrypted_secret(secrets: dict, key: str) -> str:
    encrypted = str((secrets or {}).get(key) or "").strip()
    if not encrypted:
        return ""
    return decrypt_secret(encrypted)


def resolve_decrypted_app_secret(secrets: dict) -> str:
    return resolve_decrypted_secret(secrets, "app_secret_encrypted")


def default_feishu_global_config() -> dict:
    return {
        "domain": DOMAIN_FEISHU,
        "app_id": "",
        "redirect_uri": "",
        "oauth_scopes": DEFAULT_OAUTH_SCOPES,
        "site_url": "",
        "login_enabled": False,
        "callback_mode": CALLBACK_MODE_LONG_CONNECTION,
        "auto_match_email": True,
        "url_preview_enabled": True,
        "chatops_enabled": True,
    }


def normalize_feishu_global_config(raw_config: object) -> dict:
    if raw_config in (None, ""):
        return default_feishu_global_config()
    if not isinstance(raw_config, dict):
        raise ValueError("飞书通用配置必须是 JSON 对象。")

    return {
        "domain": normalize_domain(raw_config.get("domain")),
        "app_id": str(raw_config.get("app_id") or "").strip(),
        "redirect_uri": _normalize_http_url(raw_config.get("redirect_uri"), "redirect_uri"),
        "oauth_scopes": _normalize_oauth_scopes(raw_config.get("oauth_scopes")),
        "site_url": _normalize_http_url(
            raw_config.get("site_url"),
            "site_url",
            strip_trailing_slash=True,
        ),
        "login_enabled": bool(raw_config.get("login_enabled", False)),
        "callback_mode": _normalize_callback_mode(raw_config.get("callback_mode")),
        "auto_match_email": bool(raw_config.get("auto_match_email", True)),
        "url_preview_enabled": bool(raw_config.get("url_preview_enabled", True)),
        "chatops_enabled": bool(raw_config.get("chatops_enabled", True)),
    }


def default_feishu_project_config() -> dict:
    return {
        "override_credentials": False,
        "domain": DOMAIN_FEISHU,
        "app_id": "",
        "redirect_uri": "",
        "oauth_scopes": DEFAULT_OAUTH_SCOPES,
        "callback_mode": CALLBACK_MODE_LONG_CONNECTION,
        "default_notify_enabled": False,
        "default_notify_open_ids": [],
        "default_notify_chat_ids": [],
        "default_urgent_mode": URGENT_MODE_NONE,
        "thread_aggregation_enabled": True,
        "webhook_enabled": False,
        "webhook_url": "",
    }


def normalize_feishu_project_config(raw_config: object) -> dict:
    if raw_config in (None, ""):
        return default_feishu_project_config()
    if not isinstance(raw_config, dict):
        raise ValueError("飞书项目配置必须是 JSON 对象。")

    return {
        "override_credentials": bool(raw_config.get("override_credentials", False)),
        "domain": normalize_domain(raw_config.get("domain")),
        "app_id": str(raw_config.get("app_id") or "").strip(),
        "redirect_uri": _normalize_http_url(raw_config.get("redirect_uri"), "redirect_uri"),
        "oauth_scopes": _normalize_oauth_scopes(raw_config.get("oauth_scopes")),
        "callback_mode": _normalize_callback_mode(raw_config.get("callback_mode")),
        "default_notify_enabled": bool(raw_config.get("default_notify_enabled", False)),
        "default_notify_open_ids": _normalize_string_list(raw_config.get("default_notify_open_ids")),
        "default_notify_chat_ids": _normalize_string_list(raw_config.get("default_notify_chat_ids")),
        "default_urgent_mode": _normalize_urgent_mode(raw_config.get("default_urgent_mode")),
        "thread_aggregation_enabled": bool(raw_config.get("thread_aggregation_enabled", True)),
        "webhook_enabled": bool(raw_config.get("webhook_enabled", False)),
        "webhook_url": _normalize_http_url(raw_config.get("webhook_url"), "webhook_url"),
    }


def get_feishu_runtime_credentials() -> dict:
    from plugin_system.models import PluginGlobalConfig

    record = PluginGlobalConfig.objects.filter(plugin_id=PLUGIN_ID).first()
    raw_config = record.config if record is not None else {}
    raw_secrets = record.secrets if record is not None and isinstance(record.secrets, dict) else {}
    normalized = normalize_feishu_global_config(raw_config)
    normalized["app_secret"] = resolve_decrypted_app_secret(raw_secrets)
    normalized["verification_token"] = resolve_decrypted_secret(
        raw_secrets,
        "verification_token_encrypted",
    )
    normalized["encrypt_key"] = resolve_decrypted_secret(
        raw_secrets,
        "encrypt_key_encrypted",
    )
    normalized["endpoints"] = resolve_feishu_endpoints(normalized["domain"])
    normalized["source"] = "global"
    normalized["project_id"] = None
    normalized["identity_scope"] = ""
    return normalized


def get_feishu_project_runtime_config(project) -> dict:
    from projects.models import ProjectPluginConfig

    if project is None:
        base = default_feishu_project_config()
        return {
            **base,
            "app_secret": "",
            "verification_token": "",
            "encrypt_key": "",
            "webhook_secret": "",
        }

    project_id = project.id if hasattr(project, "id") else int(project)
    record = ProjectPluginConfig.objects.filter(
        project_id=project_id,
        plugin_id=PLUGIN_ID,
    ).first()
    raw_config = record.config if record is not None else {}
    raw_secrets = record.secrets if record is not None and isinstance(record.secrets, dict) else {}
    normalized = normalize_feishu_project_config(raw_config)
    return {
        **normalized,
        "app_secret": resolve_decrypted_app_secret(raw_secrets),
        "verification_token": resolve_decrypted_secret(raw_secrets, "verification_token_encrypted"),
        "encrypt_key": resolve_decrypted_secret(raw_secrets, "encrypt_key_encrypted"),
        "webhook_secret": resolve_decrypted_secret(raw_secrets, "webhook_secret_encrypted"),
    }


def resolve_effective_feishu_credentials(project=None) -> dict:
    global_credentials = get_feishu_runtime_credentials()
    if project is None:
        return global_credentials

    project_id = project.id if hasattr(project, "id") else int(project)
    project_config = get_feishu_project_runtime_config(project_id)
    if not project_config["override_credentials"]:
        return {
            **global_credentials,
            "project_config": project_config,
        }

    effective_app_id = project_config["app_id"]
    uses_distinct_app = bool(effective_app_id) and effective_app_id != global_credentials["app_id"]
    effective_redirect_uri = project_config["redirect_uri"] or global_credentials["redirect_uri"]
    effective_domain = project_config["domain"]
    return {
        "domain": effective_domain,
        "app_id": effective_app_id,
        "app_secret": project_config["app_secret"],
        "redirect_uri": effective_redirect_uri,
        "oauth_scopes": project_config["oauth_scopes"],
        "site_url": global_credentials["site_url"],
        "login_enabled": global_credentials["login_enabled"],
        "callback_mode": project_config["callback_mode"],
        "auto_match_email": global_credentials["auto_match_email"],
        "url_preview_enabled": global_credentials["url_preview_enabled"],
        "chatops_enabled": global_credentials["chatops_enabled"],
        "verification_token": project_config["verification_token"],
        "encrypt_key": project_config["encrypt_key"],
        "endpoints": resolve_feishu_endpoints(effective_domain),
        "source": "project",
        "project_id": project_id,
        "identity_scope": project_identity_scope(project_id) if uses_distinct_app else "",
        "project_config": project_config,
    }


def is_effective_feishu_oauth_configured(project=None) -> bool:
    credentials = resolve_effective_feishu_credentials(project)
    return bool(
        credentials.get("app_id")
        and credentials.get("app_secret")
        and credentials.get("redirect_uri")
    )


def resolve_effective_site_url(credentials: dict | None = None) -> str:
    active_credentials = credentials or get_feishu_runtime_credentials()
    configured_site_url = str(active_credentials.get("site_url") or "").strip().rstrip("/")
    if configured_site_url:
        return configured_site_url
    from plugin_system.sdk.tasks import get_site_url

    host_site_url = get_site_url()
    if host_site_url:
        return host_site_url
    redirect_uri = str(active_credentials.get("redirect_uri") or "").strip()
    if redirect_uri:
        parsed = urlparse(redirect_uri)
        if parsed.scheme in {"http", "https"} and parsed.netloc:
            return f"{parsed.scheme}://{parsed.netloc}"
    return ""


def list_all_configured_feishu_apps() -> list[dict]:
    from projects.models import ProjectPluginConfig

    apps: list[dict] = []
    global_credentials = get_feishu_runtime_credentials()
    if global_credentials["app_id"] and global_credentials["app_secret"]:
        apps.append(global_credentials)

    records = ProjectPluginConfig.objects.filter(plugin_id=PLUGIN_ID).order_by("project_id")
    for record in records:
        project_config = normalize_feishu_project_config(record.config)
        if not project_config["override_credentials"]:
            continue
        raw_secrets = record.secrets if isinstance(record.secrets, dict) else {}
        app_id = project_config["app_id"]
        app_secret = resolve_decrypted_app_secret(raw_secrets)
        if not app_id or not app_secret:
            continue
        uses_distinct_app = app_id != global_credentials["app_id"]
        apps.append(
            {
                "domain": project_config["domain"],
                "app_id": app_id,
                "app_secret": app_secret,
                "redirect_uri": project_config["redirect_uri"] or global_credentials["redirect_uri"],
                "oauth_scopes": project_config["oauth_scopes"],
                "site_url": global_credentials["site_url"],
                "callback_mode": project_config["callback_mode"],
                "auto_match_email": global_credentials["auto_match_email"],
                "url_preview_enabled": global_credentials["url_preview_enabled"],
                "chatops_enabled": global_credentials["chatops_enabled"],
                "verification_token": resolve_decrypted_secret(
                    raw_secrets,
                    "verification_token_encrypted",
                ),
                "encrypt_key": resolve_decrypted_secret(raw_secrets, "encrypt_key_encrypted"),
                "endpoints": resolve_feishu_endpoints(project_config["domain"]),
                "source": "project",
                "project_id": record.project_id,
                "identity_scope": project_identity_scope(record.project_id) if uses_distinct_app else "",
            }
        )
    return apps


def list_long_connection_app_targets() -> list[dict]:
    targets: list[dict] = []
    seen_app_ids: set[str] = set()
    for app_config in list_all_configured_feishu_apps():
        if app_config.get("callback_mode") != CALLBACK_MODE_LONG_CONNECTION:
            continue
        app_id = app_config["app_id"]
        if app_id in seen_app_ids:
            continue
        seen_app_ids.add(app_id)
        targets.append(app_config)
    return targets


def bump_feishu_config_version() -> str:
    version = str(time.time_ns())
    cache.set(CONFIG_VERSION_CACHE_KEY, version, timeout=None)
    return version


def get_feishu_config_version() -> str:
    return str(cache.get(CONFIG_VERSION_CACHE_KEY) or "")


def set_feishu_ws_status(payload: dict, app_id: str = "") -> None:
    if app_id:
        cache.set(f"{WS_STATUS_APP_CACHE_PREFIX}{app_id}", payload, timeout=WS_STATUS_TTL_SECONDS)
    else:
        cache.set(WS_STATUS_CACHE_KEY, payload, timeout=WS_STATUS_TTL_SECONDS)


def get_feishu_ws_status(app_id: str = "") -> dict:
    if app_id:
        cached = cache.get(f"{WS_STATUS_APP_CACHE_PREFIX}{app_id}")
        if isinstance(cached, dict):
            return cached
    cached = cache.get(WS_STATUS_CACHE_KEY)
    if isinstance(cached, dict) and not app_id:
        return cached
    return {
        "connected": False,
        "status": "stopped",
        "connected_at": None,
        "last_heartbeat": None,
        "last_error": "",
    }


class FeishuGlobalConfigHandler(PluginGlobalConfigHandler):
    plugin_id = PLUGIN_ID

    def get_default_config(self) -> dict:
        return default_feishu_global_config()

    def normalize_config(self, value: object) -> dict:
        return normalize_feishu_global_config(value)

    def serialize_with_secrets(self, config: dict, secrets: dict) -> dict:
        normalized = normalize_feishu_global_config(config)
        decrypted_app_secret = resolve_decrypted_app_secret(secrets)
        decrypted_verification_token = resolve_decrypted_secret(
            secrets,
            "verification_token_encrypted",
        )
        decrypted_encrypt_key = resolve_decrypted_secret(secrets, "encrypt_key_encrypted")
        return {
            **normalized,
            "app_secret": mask_secret(decrypted_app_secret),
            "has_app_secret": bool(decrypted_app_secret),
            "verification_token": mask_secret(decrypted_verification_token),
            "has_verification_token": bool(decrypted_verification_token),
            "encrypt_key": mask_secret(decrypted_encrypt_key),
            "has_encrypt_key": bool(decrypted_encrypt_key),
        }

    def validate_and_split(
        self,
        raw_config: object,
        existing_config: dict,
        existing_secrets: dict,
    ) -> tuple[dict, dict]:
        if not isinstance(raw_config, dict):
            raise ValueError("飞书通用配置必须是 JSON 对象。")

        merged_input = {**normalize_feishu_global_config(existing_config), **raw_config}
        normalized_config = normalize_feishu_global_config(merged_input)
        next_secrets = dict(existing_secrets or {})

        _apply_secret_update(
            raw_config,
            next_secrets,
            plain_key="app_secret",
            encrypted_key="app_secret_encrypted",
            clear_key="clear_app_secret",
            keep_key="keep_existing_secret",
        )
        _apply_secret_update(
            raw_config,
            next_secrets,
            plain_key="verification_token",
            encrypted_key="verification_token_encrypted",
            clear_key="clear_verification_token",
            keep_key="keep_existing_verification_token",
        )
        _apply_secret_update(
            raw_config,
            next_secrets,
            plain_key="encrypt_key",
            encrypted_key="encrypt_key_encrypted",
            clear_key="clear_encrypt_key",
            keep_key="keep_existing_encrypt_key",
        )

        return normalized_config, next_secrets

    def after_save(self, config: dict) -> None:
        bump_feishu_config_version()


class FeishuProjectConfigHandler(ProjectPluginConfigHandler):
    plugin_id = PLUGIN_ID

    def get_default_config(self) -> dict:
        return default_feishu_project_config()

    def normalize_config(self, value: object) -> dict:
        return normalize_feishu_project_config(value)

    def serialize_for_project_with_secrets(self, project, config: dict, secrets: dict) -> dict:
        normalized = normalize_feishu_project_config(config)
        decrypted_app_secret = resolve_decrypted_app_secret(secrets)
        decrypted_verification_token = resolve_decrypted_secret(
            secrets,
            "verification_token_encrypted",
        )
        decrypted_encrypt_key = resolve_decrypted_secret(secrets, "encrypt_key_encrypted")
        decrypted_webhook_secret = resolve_decrypted_secret(secrets, "webhook_secret_encrypted")
        return {
            **normalized,
            "app_secret": mask_secret(decrypted_app_secret),
            "has_app_secret": bool(decrypted_app_secret),
            "verification_token": mask_secret(decrypted_verification_token),
            "has_verification_token": bool(decrypted_verification_token),
            "encrypt_key": mask_secret(decrypted_encrypt_key),
            "has_encrypt_key": bool(decrypted_encrypt_key),
            "webhook_secret": mask_secret(decrypted_webhook_secret),
            "has_webhook_secret": bool(decrypted_webhook_secret),
        }

    def validate_for_project_and_split(
        self,
        project,
        raw_config: object,
        existing_config: dict,
        existing_secrets: dict,
    ) -> tuple[dict, dict]:
        if not isinstance(raw_config, dict):
            raise ValueError("飞书项目配置必须是 JSON 对象。")

        merged_input = {**normalize_feishu_project_config(existing_config), **raw_config}
        normalized_config = normalize_feishu_project_config(merged_input)
        next_secrets = dict(existing_secrets or {})

        _apply_secret_update(
            raw_config,
            next_secrets,
            plain_key="app_secret",
            encrypted_key="app_secret_encrypted",
            clear_key="clear_app_secret",
            keep_key="keep_existing_secret",
        )
        _apply_secret_update(
            raw_config,
            next_secrets,
            plain_key="verification_token",
            encrypted_key="verification_token_encrypted",
            clear_key="clear_verification_token",
            keep_key="keep_existing_verification_token",
        )
        _apply_secret_update(
            raw_config,
            next_secrets,
            plain_key="encrypt_key",
            encrypted_key="encrypt_key_encrypted",
            clear_key="clear_encrypt_key",
            keep_key="keep_existing_encrypt_key",
        )
        _apply_secret_update(
            raw_config,
            next_secrets,
            plain_key="webhook_secret",
            encrypted_key="webhook_secret_encrypted",
            clear_key="clear_webhook_secret",
            keep_key="keep_existing_webhook_secret",
        )

        return normalized_config, next_secrets

    def after_save(self, project, config: dict) -> None:
        bump_feishu_config_version()
