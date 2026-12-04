import asyncio
from types import SimpleNamespace
from unittest.mock import patch

from django.contrib.auth import get_user_model
from django.test import TestCase
from rest_framework.test import APITestCase

from plugin_system.models import PluginGlobalConfig
from users.models import ExternalUserIdentity

from .card_callback import dispatch_card_callback
from .config_schema import FeishuGlobalConfigHandler, get_feishu_runtime_credentials
from .notifications import _collect_feishu_open_ids
from .oauth import find_or_create_feishu_user, get_feishu_binding_status, unbind_feishu_account
from .ws_listener import dispatch_ws_card_event

User = get_user_model()


class FeishuConfigAndOAuthTests(TestCase):
    def test_global_config_encrypts_and_masks_secret(self):
        handler = FeishuGlobalConfigHandler()
        config, secrets = handler.validate_and_split(
            {
                "app_id": "cli_test_app",
                "app_secret": "super-secret-value-123",
                "redirect_uri": "http://example.com/feishu-callback",
                "login_enabled": True,
                "callback_mode": "long_connection",
            },
            {},
            {},
        )
        PluginGlobalConfig.objects.create(plugin_id="feishu", config=config, secrets=secrets)
        serialized = handler.serialize_with_secrets(config, secrets)
        self.assertEqual(serialized["app_secret"], "super-***")
        self.assertTrue(serialized["has_app_secret"])

        runtime = get_feishu_runtime_credentials()
        self.assertEqual(runtime["app_secret"], "super-secret-value-123")

        _, preserved_secrets = handler.validate_and_split(
            {"app_id": "cli_test_app", "app_secret": "super-***"},
            config,
            secrets,
        )
        self.assertEqual(preserved_secrets["app_secret_encrypted"], secrets["app_secret_encrypted"])

    def test_find_or_create_aligns_with_existing_sso_union_id(self):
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
        )
        self.assertEqual(resolved.id, existing.id)
        status_payload = get_feishu_binding_status(existing)
        self.assertTrue(status_payload["bound"])
        self.assertEqual(status_payload["open_id"], "ou_alice_1")
        self.assertTrue(unbind_feishu_account(existing))
        self.assertFalse(get_feishu_binding_status(existing)["bound"])


class FeishuNotificationsAndCallbackTests(TestCase):
    def test_collect_feishu_open_ids_from_notify_channels_and_platform_users(self):
        user = User.objects.create(username="bob")
        ExternalUserIdentity.objects.create(user=user, provider="feishu", external_id="ou_bob")
        fake_task = SimpleNamespace(
            notify_enabled=True,
            notify_user_ids=[user.id],
            notify_channels={"feishu": {"enabled": True, "targets": ["ou_direct", "ou_bob"]}},
        )
        self.assertEqual(_collect_feishu_open_ids(fake_task), ["ou_bob", "ou_direct"])

    @patch("tasknexus_feishu.card_callback.forward_to_legacy_ws_client")
    def test_ws_listener_forwards_client_id_events_to_ws_bridge(self, forward_mock):
        event = SimpleNamespace(
            event=SimpleNamespace(
                action=SimpleNamespace(value={"client_id": "legacy-1", "decision": "1"}),
                operator=SimpleNamespace(open_id="ou_legacy"),
                context=SimpleNamespace(open_message_id="om_legacy"),
            )
        )
        dispatch_ws_card_event(event)
        forward_mock.assert_called_once_with(
            "legacy-1",
            {
                "type": "card_callback",
                "open_message_id": "om_legacy",
                "action": {
                    "value": {"client_id": "legacy-1", "decision": "1"},
                    "open_id": "ou_legacy",
                },
            },
        )

    @patch("tasknexus_feishu.ws_bridge.get_channel_layer")
    def test_ws_listener_works_inside_running_asyncio_event_loop(self, get_layer_mock):
        sent = []

        class DummyChannelLayer:
            async def group_send(self, group, message):
                sent.append((group, message))

        get_layer_mock.return_value = DummyChannelLayer()
        event = SimpleNamespace(
            event=SimpleNamespace(
                action=SimpleNamespace(value={"client_id": "legacy-async", "decision": "1"}),
                operator=SimpleNamespace(open_id="ou_async"),
                context=SimpleNamespace(open_message_id="om_async"),
            )
        )

        async def invoke_from_loop():
            return dispatch_ws_card_event(event)

        asyncio.run(invoke_from_loop())
        self.assertEqual(len(sent), 1)
        self.assertEqual(sent[0][0], "feishu_legacy_ws_legacy-async")
        self.assertEqual(sent[0][1]["payload"]["action"]["open_id"], "ou_async")

    @patch("tasknexus_feishu.card_callback._callback_bamboo_node", return_value=(True, ""))
    def test_dispatch_card_callback_forwards_generic_bamboo_node_callback(self, callback_mock):
        result = dispatch_card_callback(
            value={"node_id": "node_1", "node_version": "v1", "decision": "1"},
            operator_open_id="ou_approver",
            message_id="om_1",
        )
        self.assertEqual(result["toast"]["type"], "success")
        callback_mock.assert_called_once()


class FeishuViewsTests(APITestCase):
    def test_login_status_and_bound_users_views(self):
        PluginGlobalConfig.objects.create(
            plugin_id="feishu",
            config={
                "app_id": "cli_123",
                "redirect_uri": "http://example.com/feishu-callback",
                "login_enabled": True,
                "callback_mode": "long_connection",
            },
        )
        response = self.client.get("/api/feishu/login-status/")
        self.assertEqual(response.status_code, 200)
        self.assertTrue(response.data["login_enabled"])

        user = User.objects.create_user(username="tester", password="pwd")
        ExternalUserIdentity.objects.create(
            user=user,
            provider="feishu",
            external_id="ou_tester",
            display_name="测试员",
        )
        self.client.force_authenticate(user=user)
        bound_response = self.client.get("/api/feishu/bound-users/")
        self.assertEqual(bound_response.status_code, 200)
        self.assertEqual(len(bound_response.data), 1)
        self.assertEqual(bound_response.data[0]["feishu_openid"], "ou_tester")
