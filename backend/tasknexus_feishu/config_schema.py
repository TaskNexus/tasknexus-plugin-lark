import time

from django.core.cache import cache

from plugin_system.base import PluginGlobalConfigHandler
from plugin_system.crypto import decrypt_secret, encrypt_secret

PLUGIN_ID = "feishu"
CALLBACK_MODE_LONG_CONNECTION = "long_connection"
CALLBACK_MODE_HTTP = "http"
VALID_CALLBACK_MODES = {CALLBACK_MODE_LONG_CONNECTION, CALLBACK_MODE_HTTP}

CONFIG_VERSION_CACHE_KEY = "tasknexus:feishu:config_version"
WS_STATUS_CACHE_KEY = "tasknexus:feishu:ws_status"
WS_STATUS_TTL_SECONDS = 120


def default_feishu_global_config() -> dict:
    return {
        "app_id": "",
        "redirect_uri": "",
        "login_enabled": False,
        "callback_mode": CALLBACK_MODE_LONG_CONNECTION,
    }


def mask_secret(secret: str) -> str:
    if not secret:
        return ""
    return f"{secret[:6]}***" if len(secret) > 6 else "***"


def normalize_feishu_global_config(raw_config: object) -> dict:
    if raw_config in (None, ""):
        return default_feishu_global_config()
    if not isinstance(raw_config, dict):
        raise ValueError("飞书通用配置必须是 JSON 对象。")

    app_id = str(raw_config.get("app_id") or "").strip()
    redirect_uri = str(raw_config.get("redirect_uri") or "").strip()
    if redirect_uri and not (
        redirect_uri.startswith("http://") or redirect_uri.startswith("https://")
    ):
        raise ValueError("redirect_uri 必须以 http:// 或 https:// 开头。")

    callback_mode = str(
        raw_config.get("callback_mode") or CALLBACK_MODE_LONG_CONNECTION
    ).strip().lower()
    if callback_mode not in VALID_CALLBACK_MODES:
        raise ValueError(
            f"callback_mode 不合法，仅支持 {', '.join(sorted(VALID_CALLBACK_MODES))}。"
        )

    return {
        "app_id": app_id,
        "redirect_uri": redirect_uri,
        "login_enabled": bool(raw_config.get("login_enabled", False)),
        "callback_mode": callback_mode,
    }


def resolve_decrypted_app_secret(secrets: dict) -> str:
    encrypted = str(secrets.get("app_secret_encrypted") or "").strip()
    if not encrypted:
        return ""
    return decrypt_secret(encrypted)


def get_feishu_runtime_credentials() -> dict:
    from plugin_system.models import PluginGlobalConfig

    record = PluginGlobalConfig.objects.filter(plugin_id=PLUGIN_ID).first()
    raw_config = record.config if record is not None else {}
    raw_secrets = record.secrets if record is not None and isinstance(record.secrets, dict) else {}
    normalized = normalize_feishu_global_config(raw_config)
    normalized["app_secret"] = resolve_decrypted_app_secret(raw_secrets)
    return normalized


def bump_feishu_config_version() -> str:
    version = str(time.time_ns())
    cache.set(CONFIG_VERSION_CACHE_KEY, version, timeout=None)
    return version


def get_feishu_config_version() -> str:
    return str(cache.get(CONFIG_VERSION_CACHE_KEY) or "")


def set_feishu_ws_status(payload: dict) -> None:
    cache.set(WS_STATUS_CACHE_KEY, payload, timeout=WS_STATUS_TTL_SECONDS)


def get_feishu_ws_status() -> dict:
    cached = cache.get(WS_STATUS_CACHE_KEY)
    if isinstance(cached, dict):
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
        decrypted = resolve_decrypted_app_secret(secrets)
        return {
            **normalized,
            "app_secret": mask_secret(decrypted),
            "has_app_secret": bool(decrypted),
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
        next_secrets = dict(existing_secrets)

        if "app_secret" in raw_config:
            incoming_secret = str(raw_config.get("app_secret") or "").strip()
            if incoming_secret and not incoming_secret.endswith("***"):
                next_secrets["app_secret_encrypted"] = encrypt_secret(incoming_secret)
            elif not incoming_secret and not raw_config.get("keep_existing_secret", True):
                next_secrets.pop("app_secret_encrypted", None)

        return normalized_config, next_secrets

    def after_save(self, config: dict) -> None:
        bump_feishu_config_version()
