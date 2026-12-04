from pipeline.component_framework.component import Component
from pipeline.core.data.base import DataObject
from pipeline.core.flow.activity import Service
from pipeline.core.flow.io import BooleanItemSchema, StringItemSchema

from tasknexus_feishu.approval_service import (
    DEFAULT_APPROVAL_TIMEOUT,
    create_group_approval_session,
    create_private_approval_session,
    parse_open_ids,
)
from tasknexus_feishu.feishu_api import FeishuApiError
from tasknexus_feishu.models import FeishuApprovalSession

from .feishu_notify import FeishuIntSchema, FeishuStringSchema

APPROVAL_MODE_OPTIONS = [
    {"value": "all", "label": "全员通过（任一拒绝即结束）"},
    {"value": "any", "label": "任一人审批即结束"},
]


class FeishuBoolSchema(BooleanItemSchema):
    def __init__(self, description: str, default: bool = False):
        super().__init__(description=description, default=default)

    def as_dict(self):
        payload = super().as_dict()
        payload["param_type"] = "checkbox"
        return payload


def _parse_bool(value, default: bool = False) -> bool:
    if value is None or value == "":
        return default
    if isinstance(value, bool):
        return value
    return str(value).strip().lower() in {"1", "true", "yes", "on"}


def _parse_timeout(raw_value) -> int:
    if raw_value in (None, ""):
        return DEFAULT_APPROVAL_TIMEOUT
    parsed = int(str(raw_value).strip())
    if parsed <= 0:
        raise ValueError("审批超时时间必须为正整数。")
    return parsed


def _resolve_node_version(node_id: str) -> str:
    from pipeline.eri.runtime import BambooDjangoRuntime

    state = BambooDjangoRuntime().get_state(node_id)
    return str(getattr(state, "version", "") or "").strip()


class FeishuGroupApprovalService(Service):
    __need_schedule__ = True
    interval = None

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
                name="审批人列表",
                key="open_ids",
                type="string",
                required=True,
                schema=FeishuStringSchema(description="允许执行审批的飞书成员 open_id 列表", param_type="feishu_open_id"),
            ),
            self.InputItem(
                name="卡片标题",
                key="title",
                type="string",
                required=False,
                schema=FeishuStringSchema(description="群审批卡片标题", default="飞书群审批请求"),
            ),
            self.InputItem(
                name="审批正文",
                key="content",
                type="string",
                required=False,
                schema=FeishuStringSchema(description="Markdown 格式的审批详情", param_type="textarea"),
            ),
            self.InputItem(
                name="审批超时（秒）",
                key="approval_timeout",
                type="int",
                required=False,
                schema=FeishuIntSchema(description="超时未审批自动结单，默认 3600 秒", default=3600),
            ),
            self.InputItem(
                name="拒绝或超时时节点失败",
                key="fail_on_reject",
                type="bool",
                required=False,
                schema=FeishuBoolSchema(description="关闭时输出 approved=0 供下游条件分支判断", default=False),
            ),
        ]

    def outputs_format(self):
        return [
            self.OutputItem(name="是否通过", key="approved", type="string", schema=StringItemSchema(description="1 表示通过，0 表示拒绝或超时")),
            self.OutputItem(name="审批结论", key="decision", type="string", schema=StringItemSchema(description="approve / reject / timeout")),
            self.OutputItem(name="审批人 Open ID", key="approver_open_id", type="string", schema=StringItemSchema(description="执行审批的飞书成员 open_id")),
        ]

    def execute(self, data: DataObject, parent_data: DataObject) -> bool:
        chat_id = str(data.get_one_of_inputs("chat_id") or "").strip()
        if not chat_id:
            data.outputs.ex_data = "群聊 chat_id 不能为空。"
            return False

        approver_open_ids = parse_open_ids(data.get_one_of_inputs("open_ids"))
        if not approver_open_ids:
            data.outputs.ex_data = "审批人 open_ids 不能为空。"
            return False

        title = str(data.get_one_of_inputs("title") or "飞书群审批请求").strip()
        content = str(data.get_one_of_inputs("content") or "群里有一个新的审批请求，请及时处理。")
        pipeline_id = str(parent_data.get_one_of_inputs("pipeline_id") or "")

        try:
            timeout_seconds = _parse_timeout(data.get_one_of_inputs("approval_timeout"))
            node_version = _resolve_node_version(self.id)
            session = create_group_approval_session(
                pipeline_id=pipeline_id,
                node_id=self.id,
                node_version=node_version,
                chat_id=chat_id,
                approver_open_ids=approver_open_ids,
                title=title,
                content=content,
                timeout_seconds=timeout_seconds,
            )
        except (FeishuApiError, ValueError) as exc:
            data.outputs.ex_data = str(exc)
            return False

        data.set_outputs("approval_id", str(session.id))
        return True

    def schedule(self, data: DataObject, parent_data: DataObject, callback_data=None) -> bool:
        payload = callback_data if isinstance(callback_data, dict) else {}
        approved = str(payload.get("approved") or "0")
        decision = str(payload.get("decision") or ("approve" if approved == "1" else "reject"))
        approver_open_id = str(payload.get("approver_open_id") or "")

        data.set_outputs("approved", approved)
        data.set_outputs("decision", decision)
        data.set_outputs("approver_open_id", approver_open_id)
        self.finish_schedule()

        fail_on_reject = _parse_bool(data.get_one_of_inputs("fail_on_reject"), default=False)
        if approved != "1" and fail_on_reject:
            data.outputs.ex_data = "飞书群审批已超时。" if decision == "timeout" else "飞书群审批已被拒绝。"
            return False
        return True


class FeishuGroupApprovalComponent(Component):
    name = "飞书群审批"
    code = "feishu_group_approval"
    category = "飞书"
    bound_service = FeishuGroupApprovalService
    version = "1.0"
    description = "向飞书群发送带 @审批人 的交互审批卡片，基于异步事件回调唤醒流程，零构建机占用。"
    icon = "icon-[ri--checkbox-multiple-line]"


class FeishuPrivateApprovalService(Service):
    __need_schedule__ = True
    interval = None

    def inputs_format(self):
        return [
            self.InputItem(
                name="审批人列表",
                key="open_ids",
                type="string",
                required=True,
                schema=FeishuStringSchema(description="飞书审批人的 open_id 列表", param_type="feishu_open_id"),
            ),
            self.InputItem(
                name="审批模式",
                key="approval_mode",
                type="string",
                required=False,
                schema=FeishuStringSchema(
                    description="多人审批时的结单策略",
                    param_type="select",
                    enum=APPROVAL_MODE_OPTIONS,
                    default=FeishuApprovalSession.ApprovalModes.ALL,
                ),
            ),
            self.InputItem(
                name="卡片标题",
                key="title",
                type="string",
                required=False,
                schema=FeishuStringSchema(description="私聊审批卡片标题", default="飞书审批请求"),
            ),
            self.InputItem(
                name="审批正文",
                key="content",
                type="string",
                required=False,
                schema=FeishuStringSchema(description="Markdown 格式的审批详情", param_type="textarea"),
            ),
            self.InputItem(
                name="审批超时（秒）",
                key="approval_timeout",
                type="int",
                required=False,
                schema=FeishuIntSchema(description="超时未审批自动结单，默认 3600 秒", default=3600),
            ),
            self.InputItem(
                name="拒绝或超时时节点失败",
                key="fail_on_reject",
                type="bool",
                required=False,
                schema=FeishuBoolSchema(description="关闭时输出 approved=0 供下游条件分支判断", default=False),
            ),
        ]

    def outputs_format(self):
        return [
            self.OutputItem(name="是否通过", key="approved", type="string", schema=StringItemSchema(description="1 表示通过，0 表示拒绝或超时")),
            self.OutputItem(name="审批结论", key="decision", type="string", schema=StringItemSchema(description="approve / reject / timeout")),
            self.OutputItem(name="最终操作人 Open ID", key="approver_open_id", type="string", schema=StringItemSchema(description="触发审批结单的成员 open_id")),
        ]

    def execute(self, data: DataObject, parent_data: DataObject) -> bool:
        approver_open_ids = parse_open_ids(data.get_one_of_inputs("open_ids"))
        if not approver_open_ids:
            data.outputs.ex_data = "审批人 open_ids 不能为空。"
            return False

        approval_mode = str(
            data.get_one_of_inputs("approval_mode") or FeishuApprovalSession.ApprovalModes.ALL
        ).strip().lower()
        if approval_mode not in {
            FeishuApprovalSession.ApprovalModes.ALL,
            FeishuApprovalSession.ApprovalModes.ANY,
        }:
            approval_mode = FeishuApprovalSession.ApprovalModes.ALL

        title = str(data.get_one_of_inputs("title") or "飞书审批请求").strip()
        content = str(data.get_one_of_inputs("content") or "你有一个新的审批请求，请及时处理。")
        pipeline_id = str(parent_data.get_one_of_inputs("pipeline_id") or "")

        try:
            timeout_seconds = _parse_timeout(data.get_one_of_inputs("approval_timeout"))
            node_version = _resolve_node_version(self.id)
            session = create_private_approval_session(
                pipeline_id=pipeline_id,
                node_id=self.id,
                node_version=node_version,
                approver_open_ids=approver_open_ids,
                title=title,
                content=content,
                approval_mode=approval_mode,
                timeout_seconds=timeout_seconds,
            )
        except (FeishuApiError, ValueError) as exc:
            data.outputs.ex_data = str(exc)
            return False

        data.set_outputs("approval_id", str(session.id))
        return True

    def schedule(self, data: DataObject, parent_data: DataObject, callback_data=None) -> bool:
        payload = callback_data if isinstance(callback_data, dict) else {}
        approved = str(payload.get("approved") or "0")
        decision = str(payload.get("decision") or ("approve" if approved == "1" else "reject"))
        approver_open_id = str(payload.get("approver_open_id") or "")

        data.set_outputs("approved", approved)
        data.set_outputs("decision", decision)
        data.set_outputs("approver_open_id", approver_open_id)
        self.finish_schedule()

        fail_on_reject = _parse_bool(data.get_one_of_inputs("fail_on_reject"), default=False)
        if approved != "1" and fail_on_reject:
            data.outputs.ex_data = "飞书私聊审批已超时。" if decision == "timeout" else "飞书私聊审批已被拒绝。"
            return False
        return True


class FeishuPrivateApprovalComponent(Component):
    name = "飞书私聊审批"
    code = "feishu_private_approval"
    category = "飞书"
    bound_service = FeishuPrivateApprovalService
    version = "1.0"
    description = "向指定飞书成员逐一私聊发送交互审批卡片，支持全员或任一审批，异步回调零构建机占用。"
    icon = "icon-[ri--user-follow-line]"
