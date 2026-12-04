from pipeline.component_framework.component import Component
from pipeline.core.data.base import DataObject
from pipeline.core.flow.activity import Service
from pipeline.core.flow.io import IntItemSchema, StringItemSchema

from tasknexus_feishu.approval_service import parse_open_ids
from tasknexus_feishu.feishu_api import (
    FeishuApiError,
    build_markdown_card,
    generate_qrcode_png_bytes,
    require_tenant_access_token,
    send_interactive_card,
    upload_image,
)

TEMPLATE_COLOR_OPTIONS = [
    {"value": "blue", "label": "蓝色"},
    {"value": "green", "label": "绿色"},
    {"value": "orange", "label": "橙色"},
    {"value": "red", "label": "红色"},
    {"value": "grey", "label": "灰色"},
]


class FeishuStringSchema(StringItemSchema):
    def __init__(self, description: str, param_type: str = "text", enum: list | None = None, default=None):
        super().__init__(description=description, default=default)
        self._param_type = param_type
        self._enum = enum

    def as_dict(self):
        payload = super().as_dict()
        payload["param_type"] = self._param_type
        if self._enum:
            payload["enum"] = self._enum
        return payload


class FeishuIntSchema(IntItemSchema):
    def __init__(self, description: str, default=None):
        super().__init__(description=description, default=default)

    def as_dict(self):
        payload = super().as_dict()
        payload["param_type"] = "number"
        return payload


def _build_card_with_optional_qrcode(
    *,
    title: str,
    content: str,
    template: str,
    qrcode_content: str,
    qrcode_width: int | None,
    access_token: str,
) -> dict:
    image_key = ""
    if qrcode_content:
        png_bytes = generate_qrcode_png_bytes(qrcode_content)
        image_key = upload_image(png_bytes, image_type="message", access_token=access_token)
    return build_markdown_card(
        title=title,
        content=content,
        template=template,
        image_key=image_key,
        alt_text=qrcode_content or "二维码",
        custom_width=qrcode_width if image_key else None,
    )


def _parse_qrcode_width(raw_width) -> int | None:
    if raw_width in (None, ""):
        return 278
    return int(str(raw_width).strip())


class FeishuGroupNotifyService(Service):
    def inputs_format(self):
        return [
            self.InputItem(
                name="群聊 Chat ID",
                key="chat_id",
                type="string",
                required=True,
                schema=FeishuStringSchema(description="飞书群聊的 chat_id"),
            ),
            self.InputItem(
                name="卡片标题",
                key="title",
                type="string",
                required=False,
                schema=FeishuStringSchema(description="卡片标题", default="飞书群通知"),
            ),
            self.InputItem(
                name="Markdown 正文",
                key="content",
                type="string",
                required=False,
                schema=FeishuStringSchema(description="支持飞书卡片 Markdown 语法", param_type="textarea"),
            ),
            self.InputItem(
                name="二维码内容",
                key="qrcode_content",
                type="string",
                required=False,
                schema=FeishuStringSchema(description="填写后自动生成二维码并附加到卡片中"),
            ),
            self.InputItem(
                name="二维码宽度",
                key="qrcode_width",
                type="int",
                required=False,
                schema=FeishuIntSchema(description="二维码宽度（像素，范围 278~580）", default=278),
            ),
            self.InputItem(
                name="颜色模板",
                key="template",
                type="string",
                required=False,
                schema=FeishuStringSchema(
                    description="卡片头部颜色主题",
                    param_type="select",
                    enum=TEMPLATE_COLOR_OPTIONS,
                    default="blue",
                ),
            ),
            self.InputItem(
                name="幂等 UUID",
                key="uuid",
                type="string",
                required=False,
                schema=FeishuStringSchema(description="1 小时内同一 UUID 仅发送一次"),
            ),
        ]

    def outputs_format(self):
        return [
            self.OutputItem(name="消息 ID", key="message_id", type="string", schema=StringItemSchema(description="飞书返回的消息 ID")),
            self.OutputItem(name="发送结果", key="result", type="string", schema=StringItemSchema(description="success 或 failure")),
        ]

    def execute(self, data: DataObject, parent_data: DataObject) -> bool:
        chat_id = str(data.get_one_of_inputs("chat_id") or "").strip()
        if not chat_id:
            data.outputs.ex_data = "群聊 chat_id 不能为空。"
            data.set_outputs("result", "failure")
            return False

        title = str(data.get_one_of_inputs("title") or "飞书群通知").strip()
        content = str(data.get_one_of_inputs("content") or "")
        template = str(data.get_one_of_inputs("template") or "blue").strip()
        qrcode_content = str(data.get_one_of_inputs("qrcode_content") or "").strip()
        uuid_key = str(data.get_one_of_inputs("uuid") or "").strip() or None

        try:
            qrcode_width = _parse_qrcode_width(data.get_one_of_inputs("qrcode_width"))
            access_token = require_tenant_access_token()
            card = _build_card_with_optional_qrcode(
                title=title,
                content=content,
                template=template,
                qrcode_content=qrcode_content,
                qrcode_width=qrcode_width,
                access_token=access_token,
            )
            response_data = send_interactive_card(
                "chat_id",
                chat_id,
                card,
                uuid_key=uuid_key,
                access_token=access_token,
            )
        except (FeishuApiError, ValueError) as exc:
            data.outputs.ex_data = str(exc)
            data.set_outputs("result", "failure")
            return False

        data.set_outputs("message_id", str(response_data.get("message_id") or ""))
        data.set_outputs("result", "success")
        return True


class FeishuGroupNotifyComponent(Component):
    name = "飞书群卡片通知"
    code = "feishu_group_notify"
    category = "飞书"
    bound_service = FeishuGroupNotifyService
    version = "1.0"
    description = "向指定飞书群聊发送 Markdown 卡片消息，可选内网生成并附带二维码，无需占用构建机。"
    icon = "icon-[ri--chat-3-line]"


class FeishuPrivateNotifyService(Service):
    def inputs_format(self):
        return [
            self.InputItem(
                name="接收人列表",
                key="open_ids",
                type="string",
                required=True,
                schema=FeishuStringSchema(description="飞书用户 open_id 列表", param_type="feishu_open_id"),
            ),
            self.InputItem(
                name="卡片标题",
                key="title",
                type="string",
                required=False,
                schema=FeishuStringSchema(description="卡片标题", default="飞书消息通知"),
            ),
            self.InputItem(
                name="Markdown 正文",
                key="content",
                type="string",
                required=False,
                schema=FeishuStringSchema(description="支持飞书卡片 Markdown 语法", param_type="textarea"),
            ),
            self.InputItem(
                name="二维码内容",
                key="qrcode_content",
                type="string",
                required=False,
                schema=FeishuStringSchema(description="填写后自动生成二维码并附加到卡片中"),
            ),
            self.InputItem(
                name="二维码宽度",
                key="qrcode_width",
                type="int",
                required=False,
                schema=FeishuIntSchema(description="二维码宽度（像素，范围 278~580）", default=278),
            ),
            self.InputItem(
                name="颜色模板",
                key="template",
                type="string",
                required=False,
                schema=FeishuStringSchema(
                    description="卡片头部颜色主题",
                    param_type="select",
                    enum=TEMPLATE_COLOR_OPTIONS,
                    default="blue",
                ),
            ),
            self.InputItem(
                name="幂等 UUID",
                key="uuid",
                type="string",
                required=False,
                schema=FeishuStringSchema(description="1 小时内同一 UUID 仅发送一次"),
            ),
        ]

    def outputs_format(self):
        return [
            self.OutputItem(name="发送成功数", key="sent_count", type="int", schema=IntItemSchema(description="成功发送的用户数")),
            self.OutputItem(name="发送结果", key="result", type="string", schema=StringItemSchema(description="success 或 failure")),
        ]

    def execute(self, data: DataObject, parent_data: DataObject) -> bool:
        open_ids = parse_open_ids(data.get_one_of_inputs("open_ids"))
        if not open_ids:
            data.outputs.ex_data = "飞书接收人 open_ids 不能为空。"
            data.set_outputs("result", "failure")
            return False

        title = str(data.get_one_of_inputs("title") or "飞书消息通知").strip()
        content = str(data.get_one_of_inputs("content") or "")
        template = str(data.get_one_of_inputs("template") or "blue").strip()
        qrcode_content = str(data.get_one_of_inputs("qrcode_content") or "").strip()
        uuid_key = str(data.get_one_of_inputs("uuid") or "").strip() or None

        try:
            qrcode_width = _parse_qrcode_width(data.get_one_of_inputs("qrcode_width"))
            access_token = require_tenant_access_token()
            card = _build_card_with_optional_qrcode(
                title=title,
                content=content,
                template=template,
                qrcode_content=qrcode_content,
                qrcode_width=qrcode_width,
                access_token=access_token,
            )
            sent_count = 0
            for open_id in open_ids:
                send_interactive_card(
                    "open_id",
                    open_id,
                    card,
                    uuid_key=f"{uuid_key}:{open_id}" if uuid_key else None,
                    access_token=access_token,
                )
                sent_count += 1
        except (FeishuApiError, ValueError) as exc:
            data.outputs.ex_data = str(exc)
            data.set_outputs("result", "failure")
            return False

        data.set_outputs("sent_count", sent_count)
        data.set_outputs("result", "success")
        return True


class FeishuPrivateNotifyComponent(Component):
    name = "飞书私聊卡片通知"
    code = "feishu_private_notify"
    category = "飞书"
    bound_service = FeishuPrivateNotifyService
    version = "1.0"
    description = "向指定飞书成员逐一发送私聊 Markdown 卡片消息，可选附带二维码，无需占用构建机。"
    icon = "icon-[ri--mail-send-line]"
