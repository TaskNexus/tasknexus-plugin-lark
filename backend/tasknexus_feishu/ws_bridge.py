import logging
import uuid

from asgiref.sync import async_to_sync
from channels.generic.websocket import AsyncJsonWebsocketConsumer
from channels.layers import get_channel_layer

logger = logging.getLogger("django")

LEGACY_WS_GROUP_PREFIX = "feishu_legacy_ws_"


def legacy_ws_group_name(client_id: str) -> str:
    return f"{LEGACY_WS_GROUP_PREFIX}{client_id}"


def forward_to_legacy_ws_client(client_id: str, payload: dict) -> bool:
    channel_layer = get_channel_layer()
    if channel_layer is None:
        logger.warning("Channels layer 未配置，无法转发飞书卡片回调至旧客户端 %s", client_id)
        return False
    async_to_sync(channel_layer.group_send)(
        legacy_ws_group_name(client_id),
        {
            "type": "feishu.card_callback",
            "payload": payload,
        },
    )
    return True


class FeishuLegacyWSBridgeConsumer(AsyncJsonWebsocketConsumer):
    async def connect(self):
        self.client_id = str(uuid.uuid4())
        self.group_name = legacy_ws_group_name(self.client_id)
        if self.channel_layer is not None:
            await self.channel_layer.group_add(self.group_name, self.channel_name)
        await self.accept()
        await self.send_json({"type": "connected", "client_id": self.client_id})

    async def disconnect(self, close_code):
        if self.channel_layer is not None and getattr(self, "group_name", None):
            await self.channel_layer.group_discard(self.group_name, self.channel_name)

    async def receive_json(self, content, **kwargs):
        return None

    async def feishu_card_callback(self, event):
        payload = event.get("payload")
        if isinstance(payload, dict):
            await self.send_json(payload)
