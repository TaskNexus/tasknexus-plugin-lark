import base64
from datetime import timedelta
import hashlib
import json
import time
from types import SimpleNamespace
from unittest.mock import MagicMock, patch

from cryptography.hazmat.primitives import padding
from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes
from django.contrib.auth import get_user_model
from django.core.cache import cache
from django.test import TestCase
from rest_framework.test import APIClient, APITestCase

from plugin_system.crypto import encrypt_secret
from plugin_system.models import InstalledPlugin, PluginGlobalConfig, PluginManagedService
from projects.models import Project, ProjectMember, ProjectPluginConfig
from tasks.models import TaskInstance
from time_utils.utils import now
from users.models import ExternalUserIdentity
from workflows.models import WorkflowDefinition

from .approval_v4 import get_cached_approval_status, handle_approval_status_event
from .bot_events import handle_bot_chat_membership_change, handle_im_message_event, handle_url_preview_event
from .callback_security import decrypt_feishu_payload, verify_feishu_signature
from .card_callback import dispatch_card_callback
from .config_schema import (
    FeishuGlobalConfigHandler,
    FeishuProjectConfigHandler,
    get_feishu_runtime_credentials,
    list_long_connection_app_targets,
    resolve_effective_feishu_credentials,
    resolve_feishu_endpoints,
)
from .feishu_api import (
    FeishuApiError,
    build_markdown_card,
    fetch_visible_feishu_chats,
    resolve_open_ids_by_emails,
    upload_feishu_file,
)
from .mcp_tools import build_feishu_mcp_tools
from .notifications import (
    _collect_feishu_open_ids,
    _collect_feishu_targets,
    _deliver_cards,
    build_manual_intervention_card,
    build_terminal_notification_card,
    build_waiting_approval_card,
    prepare_links_with_feishu_qrcodes,
)
from .oauth import (
    build_feishu_auth_environment,
    find_or_create_feishu_user,
    get_feishu_binding_status,
    get_feishu_user_credentials,
    list_user_feishu_bindings,
    unbind_feishu_account,
)
from .plugin import FeishuPlugin

User = get_user_model()


def _encrypt_feishu_test_body(payload: dict, encrypt_key: str) -> str:
    key_bytes = hashlib.sha256(encrypt_key.encode("utf-8")).digest()
    iv = b"0123456789abcdef"
    padder = padding.PKCS7(128).padder()
    raw = json.dumps(payload, ensure_ascii=False).encode("utf-8")
    padded = padder.update(raw) + padder.finalize()
    encryptor = Cipher(algorithms.AES(key_bytes), modes.CBC(iv)).encryptor()
    ciphertext = encryptor.update(padded) + encryptor.finalize()
    return base64.b64encode(iv + ciphertext).decode("utf-8")


class FeishuConfigSecurityAndOAuthTests(TestCase):
    def setUp(self):
        cache.clear()

    def test_global_and_project_config_encrypts_masks_and_resolves_domains(self):
        global_handler = FeishuGlobalConfigHandler()
        config, secrets = global_handler.validate_and_split(
            {
                "domain": "lark",
                "app_id": "cli_global_app",
                "app_secret": "super-secret-value-123",
                "verification_token": "verify-token-999",
                "encrypt_key": "encrypt-key-888",
                "redirect_uri": "https://example.com/feishu-callback",
                "login_enabled": True,
                "callback_mode": "long_connection",
            },
            {},
            {},
        )
        PluginGlobalConfig.objects.create(plugin_id="feishu", config=config, secrets=secrets)
        serialized = global_handler.serialize_with_secrets(config, secrets)
        self.assertEqual(serialized["domain"], "lark")
        self.assertEqual(serialized["app_secret"], "super-***")
        self.assertTrue(serialized["has_verification_token"])
        self.assertTrue(serialized["has_encrypt_key"])

        runtime = get_feishu_runtime_credentials()
        self.assertEqual(runtime["app_secret"], "super-secret-value-123")
        self.assertEqual(runtime["endpoints"]["open_base_url"], "https://open.larksuite.com/open-apis")
        self.assertEqual(resolve_feishu_endpoints("feishu")["applink_host"], "applink.feishu.cn")

        owner = User.objects.create_user(username="owner_cfg", password="pwd", platform_role="OWNER")
        project = Project.objects.create(name="ProjA", description="", created_by=owner)
        project_handler = FeishuProjectConfigHandler()
        project_config, project_secrets = project_handler.validate_for_project_and_split(
            project,
            {
                "override_credentials": True,
                "domain": "feishu",
                "app_id": "cli_project_app",
                "app_secret": "proj-secret-456",
                "callback_mode": "long_connection",
                "default_notify_enabled": True,
                "default_notify_chat_ids": ["oc_default_chat"],
                "default_urgent_mode": "app",
                "webhook_enabled": True,
                "webhook_url": "https://open.feishu.cn/open-apis/bot/v2/hook/test",
                "webhook_secret": "hook-secret-777",
            },
            {},
            {},
        )
        ProjectPluginConfig.objects.create(
            project=project,
            plugin_id="feishu",
            config=project_config,
            secrets=project_secrets,
        )

        effective = resolve_effective_feishu_credentials(project)
        self.assertEqual(effective["source"], "project")
        self.assertEqual(effective["app_id"], "cli_project_app")
        self.assertEqual(effective["app_secret"], "proj-secret-456")
        self.assertEqual(effective["identity_scope"], f"project:{project.id}")

        ws_targets = list_long_connection_app_targets()
        self.assertEqual({item["app_id"] for item in ws_targets}, {"cli_global_app", "cli_project_app"})

    def test_callback_aes_decryption_and_signature_verification(self):
        encrypt_key = "my-secret-encrypt-key"
        original = {"challenge": "challenge_123", "token": "tok_abc", "type": "url_verification"}
        encrypted = _encrypt_feishu_test_body(original, encrypt_key)
        self.assertEqual(decrypt_feishu_payload(encrypted, encrypt_key), original)

        timestamp = str(int(time.time()))
        nonce = "nonce-123"
        raw_body = json.dumps({"encrypt": encrypted})
        valid_sig = hashlib.sha256(
            (timestamp + nonce + encrypt_key + raw_body).encode("utf-8")
        ).hexdigest()
        self.assertTrue(verify_feishu_signature(timestamp, nonce, encrypt_key, raw_body, valid_sig))
        self.assertFalse(verify_feishu_signature(timestamp, nonce, encrypt_key, raw_body, "bad_sig"))
        expired_ts = str(int(time.time()) - 600)
        expired_sig = hashlib.sha256(
            (expired_ts + nonce + encrypt_key + raw_body).encode("utf-8")
        ).hexdigest()
        self.assertFalse(verify_feishu_signature(expired_ts, nonce, encrypt_key, raw_body, expired_sig))

    def test_oauth_token_persistence_auto_refresh_and_auth_environment(self):
        handler = FeishuGlobalConfigHandler()
        config, secrets = handler.validate_and_split(
            {
                "app_id": "cli_oauth_app",
                "app_secret": "oauth-secret-123",
                "redirect_uri": "https://example.com/feishu-callback",
            },
            {},
            {},
        )
        PluginGlobalConfig.objects.create(plugin_id="feishu", config=config, secrets=secrets)

        existing = User.objects.create(username="alice", first_name="Alice")
        ExternalUserIdentity.objects.create(
            user=existing,
            provider="sso",
            union_id="on_union_123",
            display_name="Alice",
        )
        resolved = find_or_create_feishu_user(
            open_id="ou_alice_1",
            union_id="on_union_123",
            name="Alice",
            avatar_url="https://example.com/avatar.png",
            token_data={
                "access_token": "u-old-token",
                "refresh_token": "ur-refresh-1",
                "expires_in": 60,
                "scope": "contact:user.base:readonly offline_access",
            },
        )
        self.assertEqual(resolved.id, existing.id)
        identity = ExternalUserIdentity.objects.get(user=existing, provider="feishu", scope="")
        identity.extra["expires_at"] = (now() - timedelta(minutes=1)).isoformat()
        identity.save(update_fields=["extra"])

        with patch(
            "tasknexus_feishu.oauth.FeishuOAuthService.refresh_access_token",
            return_value={
                "access_token": "u-new-token",
                "refresh_token": "ur-refresh-2",
                "expires_in": 7200,
                "token_type": "Bearer",
                "scope": "contact:user.base:readonly offline_access",
            },
        ) as refresh_mock:
            creds = get_feishu_user_credentials(existing)
            refresh_mock.assert_called_once_with("ur-refresh-1")
            self.assertEqual(creds["access_token"], "u-new-token")
            env_vars = build_feishu_auth_environment(existing)
            self.assertEqual(env_vars["AUTH_FEISHU_OPEN_ID"], "ou_alice_1")
            self.assertEqual(env_vars["AUTH_FEISHU_ACCESS_TOKEN"], "u-new-token")
            self.assertEqual(env_vars["FEISHU_BASE_URL"], "https://open.feishu.cn/open-apis")

        accounts = list_user_feishu_bindings(existing)
        self.assertTrue(accounts["global"]["bound"])
        self.assertTrue(get_feishu_binding_status(existing)["bound"])
        self.assertTrue(unbind_feishu_account(existing))
        self.assertFalse(get_feishu_binding_status(existing)["bound"])


class FeishuNotificationsCallbacksAndEventsTests(TestCase):
    def setUp(self):
        cache.clear()
        InstalledPlugin.objects.update_or_create(
            plugin_id="feishu",
            defaults={"name": "飞书集成", "version": "2.0.0", "enabled": True},
        )
        self.owner = User.objects.create_user(
            username="owner_ev",
            password="pwd",
            email="owner@example.com",
            platform_role="OWNER",
        )
        self.member = User.objects.create_user(
            username="dev_ev",
            password="pwd",
            email="dev@example.com",
            platform_role="DEVELOPER",
        )
        self.project = Project.objects.create(name="GameProj", description="", created_by=self.owner)
        ProjectMember.objects.create(project=self.project, user=self.owner, role="OWNER")
        ProjectMember.objects.create(project=self.project, user=self.member, role="DEVELOPER")
        self.workflow = WorkflowDefinition.objects.create(
            name="ReleaseFlow",
            project=self.project,
            created_by=self.owner,
            graph_data={},
        )
        self.task = TaskInstance.objects.create(
            name="Release v1.2",
            workflow=self.workflow,
            created_by=self.owner,
            status="RUNNING",
            pipeline_id="pipe_feishu_1",
        )
        ExternalUserIdentity.objects.create(
            user=self.owner,
            provider="feishu",
            scope="",
            external_id="ou_owner_ev",
            display_name="Owner",
        )
        PluginGlobalConfig.objects.create(
            plugin_id="feishu",
            config={
                "app_id": "cli_ev_app",
                "redirect_uri": "https://wf.example.com/feishu-callback",
                "site_url": "https://wf.example.com",
                "login_enabled": True,
                "callback_mode": "long_connection",
                "auto_match_email": True,
                "url_preview_enabled": True,
                "chatops_enabled": True,
            },
            secrets={"app_secret_encrypted": encrypt_secret("sec_ev_123")},
        )

    def test_collect_targets_supports_chats_email_fallback_and_project_defaults(self):
        ProjectPluginConfig.objects.create(
            project=self.project,
            plugin_id="feishu",
            config={
                "default_notify_enabled": True,
                "default_notify_open_ids": ["ou_default_1"],
                "default_notify_chat_ids": ["oc_default_group"],
                "default_urgent_mode": "app",
            },
        )
        with patch(
            "tasknexus_feishu.notifications.resolve_open_ids_by_emails",
            return_value={"dev@example.com": "ou_dev_email"},
        ):
            fake_task = SimpleNamespace(
                workflow=self.workflow,
                notify_enabled=True,
                notify_user_ids=[self.owner.id, self.member.id],
                notify_channels={},
            )
            targets = _collect_feishu_targets(fake_task)
            self.assertEqual(targets["open_ids"], ["ou_owner_ev", "ou_dev_email", "ou_default_1"])
            self.assertEqual(targets["chat_ids"], ["oc_default_group"])
            self.assertEqual(targets["urgent_mode"], "app")

        mixed_task = SimpleNamespace(
            workflow=self.workflow,
            notify_enabled=False,
            notify_user_ids=[],
            notify_channels={
                "feishu": {
                    "enabled": True,
                    "targets": ["ou_direct", "oc_inline_chat"],
                    "chat_ids": ["oc_extra_chat"],
                }
            },
        )
        mixed_targets = _collect_feishu_targets(mixed_task)
        self.assertEqual(_collect_feishu_open_ids(mixed_task), ["ou_direct"])
        self.assertEqual(mixed_targets["chat_ids"], ["oc_inline_chat", "oc_extra_chat"])

    def test_delivery_thread_aggregation_and_urgent_buzz(self):
        targets = {
            "open_ids": ["ou_owner_ev"],
            "chat_ids": ["oc_group_1"],
            "urgent_mode": "app",
            "thread_aggregation_enabled": True,
            "use_webhook": False,
            "webhook_url": "",
            "webhook_secret": "",
            "credentials": get_feishu_runtime_credentials(),
        }
        card = build_manual_intervention_card(
            task_id=self.task.id,
            project_id=self.project.id,
            backend_node_id="node_fail_1",
            title="人工介入",
            message="节点失败",
            card_color="orange",
            capabilities={"can_retry": True, "can_skip": True, "can_revoke": True},
            error_summary="Exit code 1",
            detail_url="https://wf.example.com/tasks/1",
        )
        self.assertEqual(card["schema"], "2.0")
        self.assertTrue(any(el.get("tag") == "collapsible_panel" for el in card["body"]["elements"]))

        with (
            patch("tasknexus_feishu.notifications.require_tenant_access_token", return_value="tok_1"),
            patch(
                "tasknexus_feishu.notifications.send_interactive_card",
                side_effect=[{"message_id": "om_user_1"}, {"message_id": "om_chat_1"}],
            ) as send_mock,
            patch(
                "tasknexus_feishu.notifications.reply_interactive_card",
                side_effect=[{"message_id": "om_user_2"}, {"message_id": "om_chat_2"}],
            ) as reply_mock,
            patch("tasknexus_feishu.notifications.send_urgent_notification") as urgent_mock,
        ):
            _deliver_cards(
                task_id=self.task.id,
                card=card,
                webhook_card=None,
                targets=targets,
                should_urgent=True,
            )
            self.assertEqual(send_mock.call_count, 2)
            self.assertEqual(urgent_mock.call_count, 2)

            _deliver_cards(
                task_id=self.task.id,
                card=card,
                webhook_card=None,
                targets=targets,
                should_urgent=False,
            )
            self.assertEqual(reply_mock.call_count, 2)

    def test_manual_intervention_and_manual_approval_gate_callbacks(self):
        gate_card = build_waiting_approval_card(
            task_id=self.task.id,
            project_id=self.project.id,
            backend_node_id="node_gate_1",
            task_name=self.task.name,
            workflow_name=self.workflow.name,
            approval_title="正式发版确认",
            instructions="请核对版本号",
            detail_url="https://wf.example.com/tasks/1",
        )
        self.assertTrue(any(el.get("tag") == "form" for el in gate_card["body"]["elements"]))

        unbound_result = dispatch_card_callback(
            value={
                "action_type": "feishu_task_intervention",
                "task_id": self.task.id,
                "backend_node_id": "node_fail_1",
                "intervention_action": "retry",
            },
            operator_open_id="ou_unknown_stranger",
            message_id="om_1",
        )
        self.assertEqual(unbound_result["toast"]["type"], "error")

        with (
            patch("tasknexus_feishu.card_callback.retry_task_node", return_value=(True, "")) as retry_mock,
            patch("tasknexus_feishu.card_callback.update_card_message") as update_mock,
        ):
            retry_result = dispatch_card_callback(
                value={
                    "action_type": "feishu_task_intervention",
                    "task_id": self.task.id,
                    "backend_node_id": "node_fail_1",
                    "intervention_action": "retry",
                },
                operator_open_id="ou_owner_ev",
                message_id="om_1",
            )
            self.assertEqual(retry_result["toast"]["type"], "success")
            retry_mock.assert_called_once()
            update_mock.assert_called_once()

        with (
            patch("tasknexus_feishu.card_callback.approve_task_node", return_value=(True, "")) as approve_mock,
            patch("tasknexus_feishu.card_callback.update_card_message") as update_mock,
        ):
            gate_result = dispatch_card_callback(
                value={
                    "action_type": "feishu_manual_approval_gate",
                    "task_id": self.task.id,
                    "backend_node_id": "node_gate_1",
                    "gate_action": "approve",
                },
                form_value={"comment": "版本号已确认"},
                operator_open_id="ou_owner_ev",
                message_id="om_2",
            )
            self.assertEqual(gate_result["toast"]["type"], "success")
            approve_mock.assert_called_once()
            self.assertEqual(approve_mock.call_args.kwargs["comment"], "版本号已确认")
            update_mock.assert_called_once()

    @patch("tasknexus_feishu.card_callback.forward_to_legacy_ws_client")
    def test_internal_ws_event_forwards_legacy_client_id_with_form_value(self, forward_mock):
        PluginManagedService.objects.create(
            plugin_id="feishu",
            service_name="gateway",
            display_name="飞书长连接网关",
            plugin_version="2.0.0",
            runtime_driver=PluginManagedService.RuntimeDrivers.K8S,
            desired_state=PluginManagedService.DesiredStates.RUNNING,
            status=PluginManagedService.Statuses.READY,
            endpoint_url="http://tn-psvc-feishu-gateway:8790",
            encrypted_token=encrypt_secret("gw-secret-token"),
        )
        response = self.client.post(
            "/api/feishu/internal/ws-event/",
            data=json.dumps(
                {
                    "event_type": "card.action.trigger",
                    "app_id": "cli_ev_app",
                    "payload": {
                        "header": {"event_type": "card.action.trigger"},
                        "event": {
                            "action": {
                                "value": {"client_id": "legacy-1", "decision": "1"},
                                "form_value": {"comment": "同意发布"},
                            },
                            "operator": {"open_id": "ou_legacy"},
                            "context": {"open_message_id": "om_legacy", "open_chat_id": "oc_1"},
                        },
                    },
                }
            ),
            content_type="application/json",
            HTTP_AUTHORIZATION="Bearer gw-secret-token",
        )
        self.assertEqual(response.status_code, 200)
        forward_mock.assert_called_once_with(
            "legacy-1",
            {
                "type": "card_callback",
                "open_message_id": "om_legacy",
                "action": {
                    "value": {"client_id": "legacy-1", "decision": "1"},
                    "open_id": "ou_legacy",
                    "form_value": {"comment": "同意发布"},
                },
            },
        )

    def test_internal_ws_apps_and_worker_status_require_gateway_token_and_sync(self):
        PluginManagedService.objects.create(
            plugin_id="feishu",
            service_name="gateway",
            display_name="飞书长连接网关",
            plugin_version="2.0.0",
            runtime_driver=PluginManagedService.RuntimeDrivers.K8S,
            desired_state=PluginManagedService.DesiredStates.RUNNING,
            status=PluginManagedService.Statuses.READY,
            endpoint_url="http://tn-psvc-feishu-gateway:8790",
            encrypted_token=encrypt_secret("gw-secret-token"),
        )

        unauthorized = self.client.get("/api/feishu/internal/ws-apps/")
        self.assertEqual(unauthorized.status_code, 401)

        authorized = self.client.get(
            "/api/feishu/internal/ws-apps/",
            HTTP_AUTHORIZATION="Bearer gw-secret-token",
        )
        self.assertEqual(authorized.status_code, 200)
        body = authorized.json()
        self.assertEqual(body["primary_app_id"], "cli_ev_app")
        self.assertEqual(len(body["apps"]), 1)
        self.assertEqual(body["apps"][0]["app_id"], "cli_ev_app")
        self.assertEqual(body["apps"][0]["app_secret"], "sec_ev_123")

        mock_put_response = MagicMock(ok=True, status_code=200)
        mock_put_response.json.return_value = {"synced": 1}
        with patch("tasknexus_feishu.gateway_client.requests.put", return_value=mock_put_response) as put_mock:
            FeishuGlobalConfigHandler().after_save({})
            put_mock.assert_called_once()
            self.assertEqual(put_mock.call_args.args[0], "http://tn-psvc-feishu-gateway:8790/internal/apps")

        mock_get_response = MagicMock(ok=True, status_code=200)
        mock_get_response.json.return_value = {
            "primary_app_id": "cli_ev_app",
            "apps": {
                "cli_ev_app": {
                    "connected": True,
                    "status": "connected",
                    "connected_at": "2026-12-25T02:00:00Z",
                    "last_heartbeat": "2026-12-25T02:01:00Z",
                    "last_error": "",
                    "events_received": 5,
                }
            },
        }
        api_client = APIClient()
        api_client.force_authenticate(user=self.owner)
        with patch("tasknexus_feishu.gateway_client.requests.get", return_value=mock_get_response):
            worker_response = api_client.get("/api/feishu/worker-status/")
            self.assertEqual(worker_response.status_code, 200)
            payload = worker_response.json()
            self.assertTrue(payload["worker"]["connected"])
            self.assertEqual(payload["managed_service"]["runtime_driver"], "k8s")
            self.assertEqual(payload["managed_service"]["status"], "READY")

    def test_url_preview_chatops_and_approval_v4_event_forwarding(self):
        preview = handle_url_preview_event(
            url=f"https://wf.example.com/tasks/{self.task.id}",
            operator_open_id="ou_owner_ev",
        )
        self.assertIn("inline", preview)
        self.assertIn(self.task.name, preview["inline"]["title"])
        self.assertEqual(
            handle_url_preview_event(
                url=f"https://wf.example.com/tasks/{self.task.id}",
                operator_open_id="ou_not_bound",
            ),
            {},
        )

        with patch("tasknexus_feishu.bot_events.reply_interactive_card") as reply_mock:
            handled = handle_im_message_event(
                {
                    "sender_open_id": "ou_owner_ev",
                    "sender_type": "user",
                    "message_id": "om_cmd_1",
                    "chat_id": "oc_1",
                    "message_type": "text",
                    "content": json.dumps({"text": "/running"}),
                }
            )
            self.assertTrue(handled)
            reply_mock.assert_called_once()

        with patch("tasknexus_feishu.approval_v4.forward_approval_event_to_ws_subscribers") as ws_fwd:
            record = handle_approval_status_event(
                {"approval_code": "AP_1", "instance_code": "INST_1", "status": "APPROVED"}
            )
            self.assertEqual(record["status"], "APPROVED")
            self.assertEqual(get_cached_approval_status("INST_1")["status"], "APPROVED")
            ws_fwd.assert_called_once()

    def test_file_size_guard_chats_cache_invalidation_and_mcp_tools(self):
        with self.assertRaises(FeishuApiError):
            upload_feishu_file(b"x" * (30 * 1024 * 1024 + 1), "huge.bin")

        with (
            patch("tasknexus_feishu.feishu_api.get_tenant_access_token", return_value=("tok_1", None)),
            patch("tasknexus_feishu.feishu_api.requests.get") as get_mock,
        ):
            get_mock.return_value.status_code = 200
            get_mock.return_value.json.return_value = {
                "code": 0,
                "data": {
                    "items": [{"chat_id": "oc_release", "name": "发版群", "description": "版本通知"}],
                    "has_more": False,
                },
            }
            first = fetch_visible_feishu_chats()
            self.assertEqual(len(first["chats"]), 1)
            self.assertIn("openChatId=oc_release", first["chats"][0]["applink_url"])
            handle_bot_chat_membership_change()
            second = fetch_visible_feishu_chats()
            self.assertEqual(len(second["chats"]), 1)
            self.assertEqual(get_mock.call_count, 2)

        with (
            patch("tasknexus_feishu.feishu_api.get_tenant_access_token", return_value=("tok_1", None)),
            patch("tasknexus_feishu.feishu_api.requests.post") as post_mock,
        ):
            post_mock.return_value.status_code = 200
            post_mock.return_value.json.return_value = {
                "code": 0,
                "data": {"user_list": [{"email": "dev@example.com", "user_id": "ou_email_1"}]},
            }
            mapped = resolve_open_ids_by_emails(["dev@example.com"])
            self.assertEqual(mapped["dev@example.com"], "ou_email_1")

        plugin = FeishuPlugin()
        self.assertEqual(
            [item.key for item in plugin.get_param_control_types()],
            ["feishu_open_id", "feishu_user", "feishu_chat_id", "feishu_chat_ids"],
        )
        self.assertIn("feishu.messaging", plugin.get_services())
        self.assertIn("feishu.oauth", plugin.get_services())
        self.assertIn("feishu.approval", plugin.get_services())
        tools = {tool.name: tool for tool in build_feishu_mcp_tools()}
        self.assertEqual(len(tools), 7)
        status_out = tools["feishu_get_status"].handler(self.owner, {})
        self.assertTrue(status_out["configured"])

    def _assert_no_column_corner_radius(self, node):
        if isinstance(node, dict):
            if node.get("tag") in {"column", "column_set"}:
                self.assertNotIn("corner_radius", node)
            for value in node.values():
                self._assert_no_column_corner_radius(value)
        elif isinstance(node, list):
            for item in node:
                self._assert_no_column_corner_radius(item)

    def test_terminal_card_single_qr_hero_multi_qr_grid_fallback_and_test_send(self):
        hero_card = build_markdown_card(
            title="客户端 - 内网",
            subtitle="宝石特攻队 · 任务 #4821",
            status_tag="执行完成",
            status_tag_color="green",
            icon_token="done_outlined",
            summary="客户端 - 内网 · 执行完成",
            content="**构建分支**：`release/2.6`",
            tags=[
                {"text": "Android 内网", "color": "blue"},
                {"text": "已发布内网", "color": "green"},
            ],
            fields=[
                {"label": "分支", "value": "`release/2.6`"},
                {"label": "环境", "value": "`dev`"},
                {"label": "包体", "value": "`apk`"},
                {"label": "更新说明", "value": "这是一段很长的更新说明内容用于验证自动切换为整行展示"},
            ],
            template="green",
            links=[
                {
                    "label": "下载安装包 →",
                    "subtitle": "gem-v2.6.0.apk",
                    "url": "https://cdn.example.com/gem-v2.6.0.apk",
                    "show_qrcode": True,
                    "img_key": "img_hero_1",
                    "qrcode_caption": "扫码直接安装",
                }
            ],
            detail_url="https://wf.example.com/tasks/4821",
            footer_left="Owner · 耗时 3m 42s",
            footer_right="12-29 10:00",
        )
        self._assert_no_column_corner_radius(hero_card)
        self.assertEqual(hero_card["config"]["width_mode"], "compact")
        self.assertEqual(hero_card["header"]["subtitle"]["content"], "宝石特攻队 · 任务 #4821")
        self.assertEqual(
            [item["text"]["content"] for item in hero_card["header"]["text_tag_list"]],
            ["Android 内网", "已发布内网", "执行完成"],
        )
        self.assertEqual(hero_card["body"]["vertical_spacing"], "6px")
        self.assertEqual(hero_card["body"]["elements"][0]["tag"], "column_set")
        self.assertEqual(hero_card["body"]["elements"][0]["columns"][0]["background_style"], "blue-50")
        hero_img = hero_card["body"]["elements"][0]["columns"][1]["elements"][0]
        self.assertEqual(hero_img["img_key"], "img_hero_1")
        self.assertEqual(hero_img["scale_type"], "crop_center")
        self.assertEqual(hero_img["size"], "76px 76px")
        self.assertNotIn("custom_width", hero_img)
        bisect_rows = [
            el
            for el in hero_card["body"]["elements"]
            if el.get("tag") == "column_set" and el.get("flex_mode") == "bisect"
        ]
        self.assertEqual(len(bisect_rows), 1)
        footer_row = hero_card["body"]["elements"][-1]
        self.assertEqual(footer_row["tag"], "column_set")
        self.assertEqual(footer_row["columns"][-1]["elements"][0]["tag"], "button")
        self.assertEqual(footer_row["columns"][-1]["elements"][0]["size"], "small")

        multi_links = [
            {
                "label": f"渠道 {idx}",
                "subtitle": f"pkg-{idx}.apk",
                "url": f"https://cdn.example.com/pkg-{idx}.apk",
                "show_qrcode": True,
                "img_key": f"img_qr_{idx}",
            }
            for idx in range(1, 8)
        ]
        grid_card = build_markdown_card(
            title="多渠道打包",
            content="**渠道数**：7",
            template="green",
            links=multi_links,
            error_summary="Gradle error trace",
        )
        self._assert_no_column_corner_radius(grid_card)
        column_sets = [el for el in grid_card["body"]["elements"] if el.get("tag") == "column_set"]
        self.assertEqual(len(column_sets), 2)
        self.assertEqual(column_sets[0]["flex_mode"], "trisect")
        self.assertEqual(len(column_sets[0]["columns"]), 3)
        self.assertEqual(len(column_sets[1]["columns"]), 3)
        markdown_texts = [el["content"] for el in grid_card["body"]["elements"] if el.get("tag") == "markdown"]
        self.assertTrue(any("渠道 7" in text for text in markdown_texts))
        self.assertTrue(any(el.get("tag") == "collapsible_panel" for el in grid_card["body"]["elements"]))

        with (
            patch("tasknexus_feishu.notifications.generate_qrcode_png_bytes", return_value=b"png-bytes"),
            patch(
                "tasknexus_feishu.notifications.upload_feishu_image",
                side_effect=["img_ok_1", FeishuApiError("upload boom")],
            ) as upload_mock,
        ):
            prepared = prepare_links_with_feishu_qrcodes(
                [
                    {"label": "包1", "url": "https://cdn.example.com/1.apk", "show_qrcode": True},
                    {"label": "包1重复", "url": "https://cdn.example.com/1.apk", "show_qrcode": True},
                    {"label": "包2失败降级", "url": "https://cdn.example.com/2.apk", "show_qrcode": True},
                ],
                access_token="tok_1",
                credentials=get_feishu_runtime_credentials(),
            )
            self.assertEqual(upload_mock.call_count, 2)
            self.assertEqual(prepared[0]["img_key"], "img_ok_1")
            self.assertEqual(prepared[1]["img_key"], "img_ok_1")
            self.assertFalse(prepared[2]["show_qrcode"])

        plugin = FeishuPlugin()
        with (
            patch("tasknexus_feishu.notifications.require_tenant_access_token", return_value="tok_test"),
            patch("tasknexus_feishu.notifications.generate_qrcode_png_bytes", return_value=b"png-bytes"),
            patch("tasknexus_feishu.notifications.upload_feishu_image", return_value="img_test_qr"),
            patch(
                "tasknexus_feishu.notifications.send_interactive_card",
                return_value={"message_id": "om_test_1"},
            ) as send_card_mock,
        ):
            result = plugin.send_test_task_notification(
                self.owner,
                self.project,
                {
                    "task_id": self.task.id,
                    "card_title": "客户端 - 内网",
                    "card_subtitle": f"GameProj · 任务 #{self.task.id}",
                    "status_tag": "执行完成",
                    "card_color": "green",
                    "message": "**分支**：`release/2.6`",
                    "links": [
                        {
                            "label": "下载安装包 →",
                            "subtitle": "gem.apk",
                            "url": "https://cdn.example.com/gem.apk",
                            "show_qrcode": True,
                        }
                    ],
                },
            )
            self.assertTrue(result["ok"])
            self.assertEqual(result["message_id"], "om_test_1")
            sent_card = send_card_mock.call_args.args[2]
            self.assertIn("【预览】", sent_card["config"]["summary"]["content"])
            self.assertEqual(sent_card["config"]["width_mode"], "compact")
            self.assertNotIn("subtitle", sent_card["header"])
            self._assert_no_column_corner_radius(sent_card)

        unbound_result = plugin.send_test_task_notification(
            self.member,
            self.project,
            {"card_title": "测试", "message": "ok"},
        )
        self.assertFalse(unbound_result["ok"])
        self.assertIn("尚未绑定飞书", unbound_result["detail"])

        terminal_card = build_terminal_notification_card(
            {"card_title": "构建失败", "status_tag": "执行失败", "card_color": "red", "message": "失败", "error_summary": "boom"},
            detail_url="https://wf.example.com/tasks/1",
        )
        self._assert_no_column_corner_radius(terminal_card)

        tools = {tool.name: tool for tool in build_feishu_mcp_tools()}
        with (
            patch("tasknexus_feishu.notifications.require_tenant_access_token", return_value="tok_mcp"),
            patch("tasknexus_feishu.notifications.generate_qrcode_png_bytes", return_value=b"png-bytes"),
            patch("tasknexus_feishu.notifications.upload_feishu_image", return_value="img_mcp_qr"),
            patch(
                "tasknexus_feishu.mcp_tools.send_interactive_card",
                return_value={"message_id": "om_mcp_1"},
            ) as mcp_send_mock,
        ):
            mcp_out = tools["feishu_send_card"].handler(
                self.owner,
                {
                    "receive_id_type": "open_id",
                    "receive_id": "ou_owner_ev",
                    "title": "客户端 - 内网",
                    "subtitle": "GameProj · 任务 #99",
                    "status_tag": "执行完成",
                    "content": "**分支**：`main`",
                    "template": "green",
                    "links": [
                        {
                            "label": "下载安装包 →",
                            "url": "https://cdn.example.com/app.apk",
                            "show_qrcode": True,
                        }
                    ],
                },
            )
            self.assertTrue(mcp_out["sent"])
            self.assertEqual(mcp_out["message_id"], "om_mcp_1")
            mcp_card = mcp_send_mock.call_args.args[2]
            self.assertEqual(mcp_card["body"]["elements"][0]["tag"], "column_set")


class FeishuViewsTests(APITestCase):
    def setUp(self):
        cache.clear()
        InstalledPlugin.objects.update_or_create(
            plugin_id="feishu",
            defaults={"name": "飞书集成", "version": "2.0.0", "enabled": True},
        )
        self.owner = User.objects.create_user(
            username="tester",
            password="pwd",
            platform_role="OWNER",
        )
        PluginGlobalConfig.objects.create(
            plugin_id="feishu",
            config={
                "app_id": "cli_123",
                "redirect_uri": "http://example.com/feishu-callback",
                "login_enabled": True,
                "callback_mode": "http",
            },
            secrets={
                "app_secret_encrypted": encrypt_secret("secret_123"),
                "verification_token_encrypted": encrypt_secret("tok_verify"),
                "encrypt_key_encrypted": encrypt_secret("enc_key_123"),
            },
        )

    def test_login_status_bound_users_and_encrypted_http_callback_view(self):
        response = self.client.get("/api/feishu/login-status/")
        self.assertEqual(response.status_code, 200)
        self.assertTrue(response.data["login_enabled"])

        ExternalUserIdentity.objects.create(
            user=self.owner,
            provider="feishu",
            scope="",
            external_id="ou_tester",
            display_name="测试员",
        )
        self.client.force_authenticate(user=self.owner)
        bound_response = self.client.get("/api/feishu/bound-users/")
        self.assertEqual(bound_response.status_code, 200)
        self.assertEqual(len(bound_response.data), 1)
        self.assertEqual(bound_response.data[0]["feishu_openid"], "ou_tester")

        encrypted = _encrypt_feishu_test_body(
            {"challenge": "hello_challenge", "token": "tok_verify", "type": "url_verification"},
            "enc_key_123",
        )
        raw_body = json.dumps({"encrypt": encrypted})
        timestamp = str(int(time.time()))
        nonce = "n-1"
        signature = hashlib.sha256(
            (timestamp + nonce + "enc_key_123" + raw_body).encode("utf-8")
        ).hexdigest()

        ok_response = self.client.post(
            "/api/feishu/card-callback/",
            data=raw_body,
            content_type="application/json",
            HTTP_X_LARK_REQUEST_TIMESTAMP=timestamp,
            HTTP_X_LARK_REQUEST_NONCE=nonce,
            HTTP_X_LARK_SIGNATURE=signature,
        )
        self.assertEqual(ok_response.status_code, 200)
        self.assertEqual(ok_response.json()["challenge"], "hello_challenge")

        bad_response = self.client.post(
            "/api/feishu/card-callback/",
            data=raw_body,
            content_type="application/json",
            HTTP_X_LARK_REQUEST_TIMESTAMP=timestamp,
            HTTP_X_LARK_REQUEST_NONCE=nonce,
            HTTP_X_LARK_SIGNATURE="invalid_signature",
        )
        self.assertEqual(bad_response.status_code, 403)

        with patch(
            "tasknexus_feishu.views.fetch_bot_info",
            return_value={"app_name": "TaskNexus Bot", "avatar_url": "", "open_id": "ou_bot", "activate_status": 2},
        ):
            diag_response = self.client.post("/api/feishu/test-connection/", {}, format="json")
            self.assertEqual(diag_response.status_code, 200)
            self.assertTrue(diag_response.data["ok"])
            self.assertEqual(diag_response.data["bot"]["app_name"], "TaskNexus Bot")

    def test_feishu_avatar_fetch_oauth_contact_fallback_and_endpoint(self):
        from tasknexus_feishu.oauth import (
            extract_oauth_avatar_url,
            fetch_feishu_user_avatar,
            get_feishu_avatar_status,
        )
        from tasknexus_feishu.plugin import FeishuPlugin

        self.assertEqual(
            extract_oauth_avatar_url(
                {
                    "avatar_thumb": "https://cdn.feishu.cn/thumb.png",
                    "avatar_url": "https://cdn.feishu.cn/default.png",
                    "avatar_middle": "https://cdn.feishu.cn/middle.png",
                    "avatar_big": "https://cdn.feishu.cn/big.png",
                }
            ),
            "https://cdn.feishu.cn/big.png",
        )

        providers = FeishuPlugin().get_user_avatar_providers()
        self.assertEqual(len(providers), 1)
        self.assertEqual(providers[0].key, "feishu")
        self.assertEqual(providers[0].label_zh, "飞书头像")

        unbound_status = get_feishu_avatar_status(self.owner)
        self.assertFalse(unbound_status["available"])
        self.assertFalse(unbound_status["bound"])
        self.assertTrue(unbound_status["configured"])

        identity = ExternalUserIdentity.objects.create(
            user=self.owner,
            provider="feishu",
            scope="",
            external_id="ou_avatar_owner",
            display_name="头像用户",
            avatar_url="https://cdn.feishu.cn/old.png",
            extra={
                "access_token_encrypted": encrypt_secret("user_access_token_1"),
                "domain": "feishu",
            },
        )
        bound_status = get_feishu_avatar_status(self.owner)
        self.assertTrue(bound_status["available"])
        self.assertTrue(bound_status["bound"])
        self.assertEqual(bound_status["preview_url"], "https://cdn.feishu.cn/old.png")

        with patch(
            "tasknexus_feishu.oauth.FeishuOAuthService.get_user_info",
            return_value={
                "open_id": "ou_avatar_owner",
                "name": "头像用户新",
                "avatar_big": "https://cdn.feishu.cn/new-big.png",
            },
        ):
            fetched = fetch_feishu_user_avatar(self.owner, refresh=True)
            self.assertEqual(fetched["avatar_url"], "https://cdn.feishu.cn/new-big.png")

        identity.refresh_from_db()
        self.assertEqual(identity.avatar_url, "https://cdn.feishu.cn/new-big.png")
        self.assertEqual(identity.display_name, "头像用户新")

        with (
            patch(
                "tasknexus_feishu.oauth.FeishuOAuthService.get_user_info",
                side_effect=RuntimeError("token expired"),
            ),
            patch(
                "tasknexus_feishu.oauth.fetch_feishu_user_profile",
                return_value={
                    "open_id": "ou_avatar_owner",
                    "union_id": "",
                    "name": "通讯录姓名",
                    "avatar_url": "https://cdn.feishu.cn/contact-640.png",
                },
            ),
        ):
            contact_fetched = fetch_feishu_user_avatar(self.owner, refresh=True)
            self.assertEqual(contact_fetched["avatar_url"], "https://cdn.feishu.cn/contact-640.png")

        self.client.force_authenticate(user=self.owner)
        status_response = self.client.get("/api/auth/feishu/avatar/")
        self.assertEqual(status_response.status_code, 200)
        self.assertEqual(status_response.data["avatar_url"], "https://cdn.feishu.cn/contact-640.png")

        with patch(
            "tasknexus_feishu.views.fetch_feishu_user_avatar",
            return_value={
                "avatar_url": "https://cdn.feishu.cn/refreshed.png",
                "feishu_name": "刷新姓名",
                "open_id": "ou_avatar_owner",
                "source": "feishu",
            },
        ):
            refresh_response = self.client.get("/api/auth/feishu/avatar/?refresh=1")
            self.assertEqual(refresh_response.status_code, 200)
            self.assertEqual(refresh_response.data["avatar_url"], "https://cdn.feishu.cn/refreshed.png")

    def test_waiting_interaction_card_has_only_link_buttons_and_no_approval_callbacks(self):
        import json
        from types import SimpleNamespace
        from .notifications import build_waiting_interaction_card
        from .plugin import FeishuPlugin

        card = build_waiting_interaction_card(
            task_id=88,
            task_name="性能报告 AI 分析",
            workflow_name="自动化测试 - 性能报告 AI 自动分析",
            node_title="AI 性能分析",
            summary="发现 2 处主线程 GC 尖峰需要确认优化优先级",
            chat_full_url="https://wf.devops.gem.io/ai/sessions/123",
            detail_url="https://wf.devops.gem.io/tasks/88",
        )
        raw_card = json.dumps(card, ensure_ascii=False)
        self.assertIn("打开多轮对话确认", raw_card)
        self.assertIn("https://wf.devops.gem.io/ai/sessions/123", raw_card)
        self.assertNotIn('"callback"', raw_card)
        self.assertNotIn('"form"', raw_card)
        self.assertNotIn("feishu_manual_approval_gate", raw_card)

        delivered: list[dict] = []
        fake_task = SimpleNamespace(
            id=88,
            name="性能报告 AI 分析",
            workflow=SimpleNamespace(name="自动化测试 - 性能报告 AI 自动分析", project=None),
            notify_enabled=False,
            notify_user_ids=[],
            notify_channels={"feishu": {"enabled": True, "targets": ["ou_test_1"]}},
        )
        with (
            patch(
                "tasknexus_feishu.notifications._collect_feishu_targets",
                return_value={
                    "open_ids": ["ou_test_1"],
                    "chat_ids": [],
                    "urgent_mode": "none",
                    "thread_aggregation_enabled": True,
                    "use_webhook": False,
                    "webhook_url": "",
                    "webhook_secret": "",
                    "credentials": {"site_url": "https://wf.devops.gem.io"},
                },
            ),
            patch(
                "tasknexus_feishu.notifications._spawn_delivery",
                side_effect=lambda **kwargs: delivered.append(kwargs),
            ),
        ):
            FeishuPlugin().on_task_waiting_interaction(
                fake_task,
                "node-ai-1",
                "AI 性能分析",
                "请确认是否调整内存池上限",
                "/ai/sessions/123",
            )

        self.assertEqual(len(delivered), 1)
        delivered_json = json.dumps(delivered[0]["card"], ensure_ascii=False)
        self.assertIn("https://wf.devops.gem.io/ai/sessions/123", delivered_json)
        self.assertNotIn('"callback"', delivered_json)

    def test_oauth_login_and_bind_auto_sync_avatar_only_when_empty(self):
        from tasknexus_feishu.oauth import bind_feishu_account, find_or_create_feishu_user

        with patch("tasknexus_feishu.oauth.sync_user_avatar_from_url_if_empty") as sync_mock:
            created_user = find_or_create_feishu_user(
                open_id="ou_auto_avatar_login",
                name="飞书登录用户",
                avatar_url="https://cdn.feishu.cn/login-avatar.png",
            )
            sync_mock.assert_called_once_with(
                created_user,
                "https://cdn.feishu.cn/login-avatar.png",
                source="feishu",
            )

        with (
            patch(
                "tasknexus_feishu.oauth.FeishuOAuthService.exchange_code_for_token",
                return_value={"access_token": "tok_bind_1", "expires_in": 3600},
            ),
            patch(
                "tasknexus_feishu.oauth.FeishuOAuthService.get_user_info",
                return_value={
                    "open_id": "ou_auto_avatar_bind",
                    "union_id": "on_bind_1",
                    "name": "飞书绑定用户",
                    "avatar_big": "https://cdn.feishu.cn/bind-avatar.png",
                },
            ),
            patch("tasknexus_feishu.oauth.sync_user_avatar_from_url_if_empty") as bind_sync_mock,
        ):
            bind_feishu_account(self.owner, "code_123")
            bind_sync_mock.assert_called_once_with(
                self.owner,
                "https://cdn.feishu.cn/bind-avatar.png",
                source="feishu",
            )
