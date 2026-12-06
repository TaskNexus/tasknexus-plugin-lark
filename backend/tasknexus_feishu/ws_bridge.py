import logging
import uuid

from asgiref.sync import async_to_sync
from channels.generic.websocket import AsyncJsonWebsocketConsumer
from channels.layers import get_channel_layer

logger = logging.getLogger("django")

LEGACY_WS_GROUP_PREFIX = "feishu_legacy_ws_"
APPROVAL_WS_GROUP_PREFIX = "feishu_approval_ws_"


def legacy_ws_group_name(client_id: str) -> str:
    return f"{LEGACY_WS_GROUP_PREFIX}{client_id}"


def approval_ws_group_name(instance_code: str) -> str:
    return f"{APPROVAL_WS_GROUP_PREFIX}{instance_code}"


def forward_to_legacy_ws_client(client_id: str, payload: dict) -> bool:
    channel_layer = get_channel_layer()
    if channel_layer is None:
        logger.warning("Channels layer 未配置，无法转发飞书卡片回调至客户端 %s", client_id)
        return False
    async_to_sync(channel_layer.group_send)(
        legacy_ws_group_name(client_id),
        {
            "type": "feishu.card_callback",
            "payload": payload,
        },
    )
    return True


def forward_approval_event_to_ws_subscribers(instance_code: str, payload: dict) -> bool:
    normalized_code = str(instance_code or "").strip()
    if not normalized_code:
        return False
    channel_layer = get_channel_layer()
    if channel_layer is None:
        return False
    async_to_sync(channel_layer.group_send)(
        approval_ws_group_name(normalized_code),
        {
            "type": "feishu.approval_event",
            "payload": payload,
        },
    )
    return True


class FeishuLegacyWSBridgeConsumer(AsyncJsonWebsocketConsumer):
    async def connect(self):
        self.client_id = str(uuid.uuid4())
        self.group_name = legacy_ws_group_name(self.client_id)
        self.approval_groups: set[str] = set()
        if self.channel_layer is not None:
            await self.channel_layer.group_add(self.group_name, self.channel_name)
        await self.accept()
        await self.send_json({"type": "connected", "client_id": self.client_id})

    async def disconnect(self, close_code):
        if self.channel_layer is not None:
            if getattr(self, "group_name", None):
                await self.channel_layer.group_discard(self.group_name, self.channel_name)
            for approval_group in list(getattr(self, "approval_groups", set())):
                await self.channel_layer.group_discard(approval_group, self.channel_name)

    async def receive_json(self, content, **kwargs):
        if not isinstance(content, dict) or self.channel_layer is None:
            return None
        message_type = str(content.get("type") or "").strip()
        if message_type == "subscribe_approval":
            instance_code = str(content.get("instance_code") or "").strip()
            if instance_code:
                group_name = approval_ws_group_name(instance_code)
                await self.channel_layer.group_add(group_name, self.channel_name)
                self.approval_groups.add(group_name)
                await self.send_json({"type": "approval_subscribed", "instance_code": instance_code})
        return None

    async def feishu_card_callback(self, event):
        payload = event.get("payload")
        if isinstance(payload, dict):
            await self.send_json(payload)

    async def feishu_approval_event(self, event):
        payload = event.get("payload")
        if isinstance(payload, dict):
            await self.send_json(payload)
