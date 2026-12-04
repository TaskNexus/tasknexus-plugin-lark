import uuid

from django.db import migrations, models


class Migration(migrations.Migration):

    initial = True

    dependencies = []

    operations = [
        migrations.CreateModel(
            name="FeishuApprovalSession",
            fields=[
                ("id", models.UUIDField(default=uuid.uuid4, editable=False, primary_key=True, serialize=False)),
                ("approval_type", models.CharField(choices=[("group", "群审批"), ("private", "私聊审批")], default="group", max_length=16)),
                ("approval_mode", models.CharField(choices=[("any", "任一审批"), ("all", "全员审批")], default="any", max_length=16)),
                ("pipeline_id", models.CharField(blank=True, db_index=True, default="", max_length=64)),
                ("node_id", models.CharField(db_index=True, max_length=64)),
                ("node_version", models.CharField(blank=True, default="", max_length=64)),
                ("chat_id", models.CharField(blank=True, default="", max_length=128)),
                ("title", models.CharField(default="审批请求", max_length=255)),
                ("content", models.TextField(blank=True, default="")),
                ("approver_open_ids", models.JSONField(blank=True, default=list)),
                ("message_ids", models.JSONField(blank=True, default=dict)),
                ("decisions", models.JSONField(blank=True, default=dict)),
                ("status", models.CharField(choices=[("PENDING", "待审批"), ("APPROVED", "已通过"), ("REJECTED", "已拒绝"), ("TIMED_OUT", "已超时")], db_index=True, default="PENDING", max_length=16)),
                ("resolved_by", models.CharField(blank=True, default="", max_length=128)),
                ("expires_at", models.DateTimeField(blank=True, null=True)),
                ("resolved_at", models.DateTimeField(blank=True, null=True)),
                ("created_at", models.DateTimeField(auto_now_add=True)),
                ("updated_at", models.DateTimeField(auto_now=True)),
            ],
            options={
                "ordering": ["-created_at"],
            },
        ),
    ]
