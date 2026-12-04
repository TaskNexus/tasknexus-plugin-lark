import uuid

from django.db import models


class FeishuApprovalSession(models.Model):
    class ApprovalTypes(models.TextChoices):
        GROUP = "group", "群审批"
        PRIVATE = "private", "私聊审批"

    class ApprovalModes(models.TextChoices):
        ANY = "any", "任一审批"
        ALL = "all", "全员审批"

    class Statuses(models.TextChoices):
        PENDING = "PENDING", "待审批"
        APPROVED = "APPROVED", "已通过"
        REJECTED = "REJECTED", "已拒绝"
        TIMED_OUT = "TIMED_OUT", "已超时"

    id = models.UUIDField(primary_key=True, default=uuid.uuid4, editable=False)
    approval_type = models.CharField(
        max_length=16,
        choices=ApprovalTypes.choices,
        default=ApprovalTypes.GROUP,
    )
    approval_mode = models.CharField(
        max_length=16,
        choices=ApprovalModes.choices,
        default=ApprovalModes.ANY,
    )
    pipeline_id = models.CharField(max_length=64, blank=True, default="", db_index=True)
    node_id = models.CharField(max_length=64, db_index=True)
    node_version = models.CharField(max_length=64, blank=True, default="")
    chat_id = models.CharField(max_length=128, blank=True, default="")
    title = models.CharField(max_length=255, default="审批请求")
    content = models.TextField(blank=True, default="")
    approver_open_ids = models.JSONField(default=list, blank=True)
    message_ids = models.JSONField(default=dict, blank=True)
    decisions = models.JSONField(default=dict, blank=True)
    status = models.CharField(
        max_length=16,
        choices=Statuses.choices,
        default=Statuses.PENDING,
        db_index=True,
    )
    resolved_by = models.CharField(max_length=128, blank=True, default="")
    expires_at = models.DateTimeField(null=True, blank=True)
    resolved_at = models.DateTimeField(null=True, blank=True)
    created_at = models.DateTimeField(auto_now_add=True)
    updated_at = models.DateTimeField(auto_now=True)

    class Meta:
        ordering = ["-created_at"]

    def __str__(self):
        return f"FeishuApprovalSession<{self.id}:{self.approval_type}:{self.status}>"
