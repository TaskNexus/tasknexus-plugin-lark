import base64
import hashlib
import hmac
import json
import time

from cryptography.hazmat.primitives import padding
from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes

from .config_schema import (
    list_all_configured_feishu_apps,
    resolve_effective_feishu_credentials,
)

MAX_SIGNATURE_SKEW_SECONDS = 300


class FeishuCallbackSecurityError(Exception):
    def __init__(self, message: str, status_code: int = 403):
        super().__init__(message)
        self.status_code = status_code


def decrypt_feishu_payload(encrypt_text: str, encrypt_key: str) -> dict:
    if not encrypt_key:
        raise FeishuCallbackSecurityError("未配置飞书 Encrypt Key，无法解密加密回调请求。", 400)
    try:
        raw_cipher = base64.b64decode(encrypt_text)
        if len(raw_cipher) <= 16:
            raise ValueError("密文长度不足。")
        key_bytes = hashlib.sha256(encrypt_key.encode("utf-8")).digest()
        iv = raw_cipher[:16]
        ciphertext = raw_cipher[16:]
        decryptor = Cipher(algorithms.AES(key_bytes), modes.CBC(iv)).decryptor()
        padded = decryptor.update(ciphertext) + decryptor.finalize()
        unpadder = padding.PKCS7(128).unpadder()
        plaintext = unpadder.update(padded) + unpadder.finalize()
        parsed = json.loads(plaintext.decode("utf-8"))
    except Exception as exc:
        raise FeishuCallbackSecurityError("飞书回调载荷解密失败，请核对 Encrypt Key 配置。", 403) from exc
    if not isinstance(parsed, dict):
        raise FeishuCallbackSecurityError("解密后的飞书回调载荷不是合法 JSON 对象。", 400)
    return parsed


def verify_feishu_signature(
    timestamp: str,
    nonce: str,
    encrypt_key: str,
    raw_body: bytes | str,
    signature: str,
    max_skew_seconds: int = MAX_SIGNATURE_SKEW_SECONDS,
) -> bool:
    if not encrypt_key:
        return True
    if not timestamp or not nonce or not signature:
        return False
    try:
        request_time = int(str(timestamp).strip())
    except (TypeError, ValueError):
        return False
    if max_skew_seconds > 0 and abs(int(time.time()) - request_time) > max_skew_seconds:
        return False
    body_bytes = raw_body.encode("utf-8") if isinstance(raw_body, str) else raw_body
    source = timestamp.encode("utf-8") + nonce.encode("utf-8") + encrypt_key.encode("utf-8") + body_bytes
    expected = hashlib.sha256(source).hexdigest()
    return hmac.compare_digest(expected, str(signature).strip())


def _extract_verification_token(payload: dict) -> str:
    header = payload.get("header")
    if isinstance(header, dict) and header.get("token"):
        return str(header.get("token") or "").strip()
    return str(payload.get("token") or "").strip()


def _extract_header_app_id(payload: dict) -> str:
    header = payload.get("header")
    if isinstance(header, dict) and header.get("app_id"):
        return str(header.get("app_id") or "").strip()
    return str(payload.get("app_id") or "").strip()


def _select_candidate_configs(project_id: int | None = None) -> list[dict]:
    if project_id is not None:
        return [resolve_effective_feishu_credentials(project_id)]
    candidates = list_all_configured_feishu_apps()
    if candidates:
        return candidates
    return [resolve_effective_feishu_credentials(None)]


def parse_and_verify_http_callback(request, project_id: int | None = None) -> tuple[dict, dict]:
    raw_body = request.body
    try:
        outer_payload = json.loads(raw_body)
    except (json.JSONDecodeError, UnicodeDecodeError) as exc:
        raise FeishuCallbackSecurityError("请求体必须是合法 JSON。", 400) from exc
    if not isinstance(outer_payload, dict):
        raise FeishuCallbackSecurityError("请求体必须是 JSON 对象。", 400)

    candidates = _select_candidate_configs(project_id)
    timestamp = str(request.headers.get("X-Lark-Request-Timestamp") or "").strip()
    nonce = str(request.headers.get("X-Lark-Request-Nonce") or "").strip()
    signature = str(request.headers.get("X-Lark-Signature") or "").strip()

    matched_credentials = candidates[0]
    payload = outer_payload

    if "encrypt" in outer_payload:
        encrypt_text = str(outer_payload.get("encrypt") or "").strip()
        decrypted = None
        for candidate in candidates:
            encrypt_key = str(candidate.get("encrypt_key") or "").strip()
            if not encrypt_key:
                continue
            try:
                decrypted = decrypt_feishu_payload(encrypt_text, encrypt_key)
                matched_credentials = candidate
                break
            except FeishuCallbackSecurityError:
                continue
        if decrypted is None:
            raise FeishuCallbackSecurityError("飞书加密回调解密失败，请检查 Encrypt Key 配置。", 403)
        payload = decrypted
    else:
        header_app_id = _extract_header_app_id(outer_payload)
        if header_app_id:
            for candidate in candidates:
                if candidate.get("app_id") == header_app_id:
                    matched_credentials = candidate
                    break

    encrypt_key = str(matched_credentials.get("encrypt_key") or "").strip()
    is_url_verification = payload.get("type") == "url_verification" or bool(payload.get("challenge"))
    if encrypt_key and (signature or not is_url_verification):
        if not verify_feishu_signature(timestamp, nonce, encrypt_key, raw_body, signature):
            raise FeishuCallbackSecurityError("飞书回调签名校验失败或请求已过期。", 403)

    expected_token = str(matched_credentials.get("verification_token") or "").strip()
    if expected_token:
        received_token = _extract_verification_token(payload)
        if not received_token or not hmac.compare_digest(expected_token, received_token):
            raise FeishuCallbackSecurityError("飞书回调 Verification Token 校验失败。", 403)

    return payload, matched_credentials
