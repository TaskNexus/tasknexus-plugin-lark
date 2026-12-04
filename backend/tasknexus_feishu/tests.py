from types import SimpleNamespace
from unittest.mock import MagicMock, patch

from django.contrib.auth import get_user_model
from django.test import TestCase
from rest_framework.test import APITestCase

from plugin_system.models import PluginGlobalConfig
from users.models import ExternalUserIdentity

from .approval_service import (
    create_group_approval_session,
    create_private_approval_session,
    expire_approval_session,
    handle_card_action,
)
from .components.collections.feishu_notify import (
    FeishuGroupNotifyService,
    FeishuPrivateNotifyService,
)
from .config_schema import FeishuGlobalConfigHandler, get_feishu_runtime_credentials
from .models import FeishuApprovalSession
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


class FeishuApprovalAndComponentsTests(TestCase):
    @patch("tasknexus_feishu.approval_service._schedule_timeout_task")
    @patch("tasknexus_feishu.approval_service.send_interactive_card", return_value={"message_id": "om_1"})
    @patch("tasknexus_feishu.approval_service._invoke_bamboo_callback", return_value=(True, ""))
    def test_group_approval_validates_operator_and_resolves_once(
        self,
        callback_mock,
        send_mock,
        schedule_mock,
    ):
        session = create_group_approval_session(
            pipeline_id="pipe_1",
            node_id="node_1",
            node_version="v1",
            chat_id="oc_chat_1",
            approver_open_ids=["ou_approver_1"],
            title="发布审批",
            content="确认发布",
            timeout_seconds=600,
        )
        schedule_mock.assert_called_once()
        send_mock.assert_called_once()

        denied = handle_card_action(
            value={"approval_id": str(session.id), "decision": "1"},
            operator_open_id="ou_stranger",
        )
        self.assertEqual(denied["toast"]["type"], "warning")
        callback_mock.assert_not_called()

        approved = handle_card_action(
            value={"approval_id": str(session.id), "decision": "1"},
            operator_open_id="ou_approver_1",
        )
        self.assertEqual(approved["toast"]["type"], "success")
        self.assertIn("card", approved)
        callback_mock.assert_called_once()
        session.refresh_from_db()
        self.assertEqual(session.status, FeishuApprovalSession.Statuses.APPROVED)

        duplicate = handle_card_action(
            value={"approval_id": str(session.id), "decision": "0"},
            operator_open_id="ou_approver_1",
        )
        self.assertEqual(duplicate["toast"]["type"], "info")

    @patch("tasknexus_feishu.approval_service._schedule_timeout_task")
    @patch("tasknexus_feishu.approval_service.send_interactive_card", return_value={"message_id": "om_2"})
    @patch("tasknexus_feishu.approval_service._invoke_bamboo_callback", return_value=(True, ""))
    def test_private_approval_all_mode_waits_for_all_approvers(
        self,
        callback_mock,
        send_mock,
        schedule_mock,
    ):
        session = create_private_approval_session(
            pipeline_id="pipe_2",
            node_id="node_2",
            node_version="v2",
            approver_open_ids=["ou_1", "ou_2"],
            title="双人审批",
            content="请确认",
            approval_mode=FeishuApprovalSession.ApprovalModes.ALL,
        )
        handle_card_action(
            value={"approval_id": str(session.id), "decision": "1"},
            operator_open_id="ou_1",
        )
        callback_mock.assert_not_called()

        handle_card_action(
            value={"approval_id": str(session.id), "decision": "1"},
            operator_open_id="ou_2",
        )
        callback_mock.assert_called_once()
        session.refresh_from_db()
        self.assertEqual(session.status, FeishuApprovalSession.Statuses.APPROVED)

    @patch("tasknexus_feishu.approval_service.update_card_message")
    @patch("tasknexus_feishu.approval_service._invoke_bamboo_callback", return_value=(True, ""))
    def test_expire_approval_session_marks_timed_out_and_calls_back(self, callback_mock, update_mock):
        session = FeishuApprovalSession.objects.create(
            node_id="node_timeout",
            node_version="v1",
            approver_open_ids=["ou_1"],
            message_ids={"chat": "om_timeout"},
        )
        self.assertTrue(expire_approval_session(str(session.id)))
        session.refresh_from_db()
        self.assertEqual(session.status, FeishuApprovalSession.Statuses.TIMED_OUT)
        update_mock.assert_called_once()
        callback_mock.assert_called_once()

    @patch("tasknexus_feishu.components.collections.feishu_notify.upload_image", return_value="img_key_1")
    @patch("tasknexus_feishu.components.collections.feishu_notify.generate_qrcode_png_bytes", return_value=b"png")
    @patch("tasknexus_feishu.components.collections.feishu_notify.require_tenant_access_token", return_value="tok")
    @patch("tasknexus_feishu.components.collections.feishu_notify.send_interactive_card", return_value={"message_id": "om_notify"})
    def test_group_and_private_notify_components(self, send_mock, token_mock, qr_mock, upload_mock):
        class DummyData:
            def __init__(self, inputs):
                self._inputs = inputs
                self.outputs = SimpleNamespace()

            def get_one_of_inputs(self, key, default=None):
                return self._inputs.get(key, default)

            def set_outputs(self, key, value):
                setattr(self.outputs, key, value)

        group_data = DummyData(
            {
                "chat_id": "oc_group_1",
                "title": "版本发布",
                "content": "扫码下载",
                "qrcode_content": "https://example.com/app",
                "qrcode_width": 320,
            }
        )
        self.assertTrue(FeishuGroupNotifyService().execute(group_data, DummyData({})))
        self.assertEqual(group_data.outputs.result, "success")
        self.assertEqual(group_data.outputs.message_id, "om_notify")

        private_data = DummyData(
            {
                "open_ids": '["ou_a", "ou_b"]',
                "title": "私聊通知",
                "content": "内容",
            }
        )
        self.assertTrue(FeishuPrivateNotifyService().execute(private_data, DummyData({})))
        self.assertEqual(private_data.outputs.sent_count, 2)

    def test_collect_feishu_open_ids_from_notify_channels_and_platform_users(self):
        user = User.objects.create(username="bob")
        ExternalUserIdentity.objects.create(user=user, provider="feishu", external_id="ou_bob")
        fake_task = SimpleNamespace(
            notify_enabled=True,
            notify_user_ids=[user.id],
            notify_channels={"feishu": {"enabled": True, "targets": ["ou_direct", "ou_bob"]}},
        )
        self.assertEqual(_collect_feishu_open_ids(fake_task), ["ou_bob", "ou_direct"])

    @patch("tasknexus_feishu.ws_listener.forward_to_legacy_ws_client")
    def test_ws_listener_forwards_legacy_client_id_events(self, forward_mock):
        event = SimpleNamespace(
            event=SimpleNamespace(
                action=SimpleNamespace(value={"client_id": "legacy-1", "decision": "1"}),
                operator=SimpleNamespace(open_id="ou_legacy"),
                context=SimpleNamespace(open_message_id="om_legacy"),
            )
        )
        dispatch_ws_card_event(event)
        forward_mock.assert_called_once()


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
