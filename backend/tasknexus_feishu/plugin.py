from django.urls import re_path

from plugin_system.base import (
    PluginBackgroundWorker,
    PluginGlobalConfigHandler,
    PluginParamControlType,
    PluginUrlMount,
    TaskNexusPlugin,
)

from .config_schema import FeishuGlobalConfigHandler, PLUGIN_ID


class FeishuPlugin(TaskNexusPlugin):
    plugin_id = PLUGIN_ID
    name = "飞书集成"
    version = "1.0.0"
    description = (
        "提供飞书扫码与 OAuth 登录、账号绑定、任务执行与人工介入卡片通知、"
        "飞书成员参数控件、内置长连接卡片回调监听以及 4 个原生飞书通知/审批工作流组件。"
    )

    def get_django_apps(self) -> list[str]:
        return ["tasknexus_feishu.apps.FeishuConfig"]

    def get_component_paths(self) -> list[str]:
        return ["tasknexus_feishu.components"]

    def get_celery_imports(self) -> list[str]:
        return ["tasknexus_feishu.tasks"]

    def get_url_mounts(self) -> list[PluginUrlMount]:
        return [
            PluginUrlMount(prefix="api/auth/feishu/", urlconf="tasknexus_feishu.auth_urls"),
            PluginUrlMount(prefix="api/feishu/", urlconf="tasknexus_feishu.urls"),
        ]

    def get_websocket_urlpatterns(self) -> list:
        from .ws_bridge import FeishuLegacyWSBridgeConsumer

        return [
            re_path(r"^feishu/ws/?$", FeishuLegacyWSBridgeConsumer.as_asgi()),
        ]

    def get_background_workers(self) -> list[PluginBackgroundWorker]:
        from .ws_listener import run_feishu_ws_listener

        return [
            PluginBackgroundWorker(
                name="feishu_ws_listener",
                target=run_feishu_ws_listener,
                description="飞书卡片事件长连接监听守护",
            )
        ]

    def get_param_control_types(self) -> list[PluginParamControlType]:
        return [
            PluginParamControlType(
                key="feishu_open_id",
                supported_value_types=("string",),
                multi_value_default=True,
                label_zh="飞书成员",
                label_en="Feishu member",
            )
        ]

    def get_global_config_handler(self) -> PluginGlobalConfigHandler:
        return FeishuGlobalConfigHandler()

    def on_task_notify(self, task, final_status: str) -> None:
        from .notifications import dispatch_task_terminal_feishu_notification

        dispatch_task_terminal_feishu_notification(task, final_status)

    def on_task_manual_intervention(self, task, failed_node_id: str) -> None:
        from .notifications import dispatch_manual_intervention_feishu_notification

        dispatch_manual_intervention_feishu_notification(task, failed_node_id)
