from django.db import migrations


class Migration(migrations.Migration):
    dependencies = [
        ("feishu", "0001_initial"),
    ]

    operations = [
        migrations.DeleteModel(
            name="FeishuApprovalSession",
        ),
    ]
