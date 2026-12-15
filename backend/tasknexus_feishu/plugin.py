from django.urls import re_path

from plugin_system.base import (
    PluginAuthProvider,
    PluginBackgroundWorker,
    PluginGlobalConfigHandler,
    PluginMcpTool,
    PluginParamControlType,
    PluginThirdPartyAccountProvider,
    PluginUrlMount,
    PluginUserAvatarProvider,
    PluginWorkflowSpecDoc,
    ProjectPluginConfigHandler,
    TaskNexusPlugin,
)

from .config_schema import (
    FeishuGlobalConfigHandler,
    FeishuProjectConfigHandler,
    PLUGIN_ID,
    get_feishu_runtime_credentials,
    is_effective_feishu_oauth_configured,
)


class FeishuPlugin(TaskNexusPlugin):
    plugin_id = PLUGIN_ID
    name = "飞书集成"
    version = "1.3.0"
    description = (
        "提供飞书/Lark 多域名与项目级凭证覆盖、扫码与 OAuth 令牌自动刷新、"
        "第三方账号环境变量注入、群聊与通讯录参数控件、Card 2.0 表单直批与话题加急通知、"
        "链接预览与 ChatOps、文件推送、官方审批 V4、跨插件服务与 MCP 工具。"
    )

    def get_django_apps(self) -> list[str]:
        return ["tasknexus_feishu.apps.FeishuConfig"]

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
                description="飞书多应用长连接事件与回调守护",
            )
        ]

    def get_param_control_types(self) -> list[PluginParamControlType]:
        return [
            PluginParamControlType(
                key="feishu_open_id",
                supported_value_types=("string",),
                multi_value_default=True,
                label_zh="飞书成员（多选）",
                label_en="Feishu members (Multi)",
            ),
            PluginParamControlType(
                key="feishu_user",
                supported_value_types=("string",),
                multi_value_default=False,
                label_zh="飞书成员（单选）",
                label_en="Feishu member (Single)",
            ),
            PluginParamControlType(
                key="feishu_chat_id",
                supported_value_types=("string",),
                multi_value_default=False,
                label_zh="飞书群聊（单选）",
                label_en="Feishu group chat (Single)",
            ),
            PluginParamControlType(
                key="feishu_chat_ids",
                supported_value_types=("string",),
                multi_value_default=True,
                label_zh="飞书群聊（多选）",
                label_en="Feishu group chats (Multi)",
            ),
        ]

    def get_global_config_handler(self) -> PluginGlobalConfigHandler:
        return FeishuGlobalConfigHandler()

    def get_project_config_handler(self) -> ProjectPluginConfigHandler:
        return FeishuProjectConfigHandler()

    def get_auth_providers(self) -> list[PluginAuthProvider]:
        def get_login_status():
            credentials = get_feishu_runtime_credentials()
            enabled = bool(
                credentials.get("login_enabled")
                and credentials.get("app_id")
                and credentials.get("redirect_uri")
            )
            return {
                "login_enabled": enabled,
                "domain": credentials.get("domain", "feishu"),
            }

        return [
            PluginAuthProvider(
                key=PLUGIN_ID,
                label_zh="飞书登录",
                label_en="Feishu Login",
                get_login_status=get_login_status,
            )
        ]

    def get_third_party_account_providers(self) -> list[PluginThirdPartyAccountProvider]:
        from .oauth import (
            build_feishu_auth_environment,
            get_feishu_user_credentials,
            is_user_feishu_bound,
        )

        return [
            PluginThirdPartyAccountProvider(
                key=PLUGIN_ID,
                label_zh="飞书账号",
                label_en="Feishu account",
                is_project_configured=is_effective_feishu_oauth_configured,
                is_user_bound=is_user_feishu_bound,
                build_auth_environment=build_feishu_auth_environment,
                get_credentials=get_feishu_user_credentials,
                unconfigured_message="当前尚未配置飞书应用 OAuth 凭证，请联系管理员在飞书插件配置页完成设置。",
                unbound_message="当前工作流需要飞书账号授权，请先在个人设置绑定对应的飞书账号。",
            )
        ]

    def get_user_avatar_providers(self) -> list[PluginUserAvatarProvider]:
        from .oauth import fetch_feishu_user_avatar, get_feishu_avatar_status

        return [
            PluginUserAvatarProvider(
                key=PLUGIN_ID,
                label_zh="飞书头像",
                label_en="Feishu Avatar",
                get_status=get_feishu_avatar_status,
                fetch_avatar=fetch_feishu_user_avatar,
            )
        ]

    def get_services(self) -> dict:
        from .approval_v4 import (
            cancel_approval_instance,
            create_approval_instance,
            get_approval_definition,
            get_approval_instance,
        )
        from .docs_service import (
            fetch_document_content,
            list_wiki_children,
        )
        from .feishu_api import (
            build_markdown_card,
            fetch_visible_feishu_chats,
            fetch_visible_feishu_users,
            reply_interactive_card,
            send_file_message,
            send_image_message,
            send_interactive_card,
            send_urgent_notification,
            upload_feishu_file,
            upload_feishu_image,
        )
        from .oauth import (
            fetch_feishu_user_avatar,
            get_feishu_avatar_status,
            get_feishu_user_credentials,
            resolve_user_open_id,
        )

        def send_user_card(open_id: str, title: str, content: str, template: str = "blue", project=None, detail_url: str = ""):
            card = build_markdown_card(title=title, content=content, template=template, detail_url=detail_url)
            return send_interactive_card("open_id", open_id, card, project=project)

        def send_chat_card(chat_id: str, title: str, content: str, template: str = "blue", project=None, detail_url: str = ""):
            card = build_markdown_card(title=title, content=content, template=template, detail_url=detail_url)
            return send_interactive_card("chat_id", chat_id, card, project=project)

        return {
            "feishu.messaging": {
                "build_markdown_card": build_markdown_card,
                "send_user_card": send_user_card,
                "send_chat_card": send_chat_card,
                "send_interactive_card": send_interactive_card,
                "reply_interactive_card": reply_interactive_card,
                "send_urgent_notification": send_urgent_notification,
                "upload_file": upload_feishu_file,
                "upload_image": upload_feishu_image,
                "send_file_message": send_file_message,
                "send_image_message": send_image_message,
                "list_chats": fetch_visible_feishu_chats,
                "list_visible_users": fetch_visible_feishu_users,
            },
            "feishu.oauth": {
                "get_user_credentials": get_feishu_user_credentials,
                "resolve_user_open_id": resolve_user_open_id,
                "get_user_avatar_status": get_feishu_avatar_status,
                "fetch_user_avatar": fetch_feishu_user_avatar,
            },
            "feishu.approval": {
                "get_definition": get_approval_definition,
                "create_instance": create_approval_instance,
                "get_instance": get_approval_instance,
                "cancel_instance": cancel_approval_instance,
            },
            "feishu.docs": {
                "fetch_document_content": fetch_document_content,
                "list_wiki_children": list_wiki_children,
            },
        }

    def get_mcp_tools(self) -> list[PluginMcpTool]:
        from .mcp_tools import build_feishu_mcp_tools

        return build_feishu_mcp_tools()

    def get_workflow_spec_docs(self) -> list[PluginWorkflowSpecDoc]:
        return [
            PluginWorkflowSpecDoc(
                title="Feishu / Lark Integration",
                order=40,
                markdown=(
                    "Capabilities provided by the `feishu` plugin:\n"
                    "- Parameter controls: `feishu_open_id` (multi member), `feishu_user` (single member), "
                    "`feishu_chat_id` (single group chat), `feishu_chat_ids` (multi group chats).\n"
                    "- Third-party account (`feishu`): automatically injects `AUTH_FEISHU_OPEN_ID`, "
                    "`AUTH_FEISHU_UNION_ID`, `AUTH_FEISHU_ACCESS_TOKEN`, `AUTH_FEISHU_DOMAIN`, and `FEISHU_BASE_URL`.\n"
                    "- Interactive approvals: built-in `manual_approval` gates and failed nodes automatically "
                    "push Card 2.0 action cards with permission-checked callbacks, thread aggregation, and optional urgent buzz."
                ),
            )
        ]

    def on_task_notify(self, task, final_status: str) -> None:
        from .notifications import dispatch_task_terminal_feishu_notification

        dispatch_task_terminal_feishu_notification(task, final_status)

    def on_task_manual_intervention(self, task, failed_node_id: str) -> None:
        from .notifications import dispatch_manual_intervention_feishu_notification

        dispatch_manual_intervention_feishu_notification(task, failed_node_id)

    def on_task_waiting_approval(
        self,
        task,
        backend_node_id: str,
        title: str,
        instructions: str,
    ) -> None:
        from .notifications import dispatch_waiting_approval_feishu_notification

        dispatch_waiting_approval_feishu_notification(task, backend_node_id, title, instructions)

    def on_task_waiting_interaction(
        self,
        task,
        backend_node_id: str,
        title: str,
        summary: str,
        chat_url: str,
    ) -> None:
        from .notifications import dispatch_waiting_interaction_feishu_notification

        dispatch_waiting_interaction_feishu_notification(task, backend_node_id, title, summary, chat_url)
