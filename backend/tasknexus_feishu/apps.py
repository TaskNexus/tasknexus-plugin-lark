from django.apps import AppConfig


class FeishuConfig(AppConfig):
    default_auto_field = "django.db.models.BigAutoField"
    name = "tasknexus_feishu"
    label = "feishu"
    verbose_name = "飞书集成"
