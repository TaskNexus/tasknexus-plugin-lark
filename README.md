# TaskNexus Lark / Feishu Plugin (`tasknexus-plugin-lark`)

官方飞书集成插件（`plugin_id: feishu`），基于 TaskNexus Plugin SDK v2.1.0 构建，整合以下完整能力：

- 飞书应用凭证加密管理与回调模式配置（`/plugins/feishu/config`）
- 飞书扫码登录、OAuth 网页登录及个人账号绑定/解绑（与 GEM SSO 自动按 `union_id` 对齐）
- 任务终态（完成/失败/撤销）及节点失败人工介入飞书卡片推送
- 工作流参数控件 `feishu_open_id`（支持项目成员与已绑定飞书成员多选）
- 内置 `lark_oapi.ws.Client` 长连接守护（运行于宿主 `run_plugin_workers`，免除独立 Go 容器），同时保留 `/api/feishu/card-callback/` 与过渡期 `/feishu/ws` 兼容
- 4 个原生 Bamboo-engine 工作流组件：
  - `feishu_group_notify`：飞书群卡片通知（支持内网二维码生成上传）
  - `feishu_private_notify`：飞书私聊卡片通知（支持内网二维码生成上传）
  - `feishu_group_approval`：飞书群审批（纯事件回调驱动 + 超时结单）
  - `feishu_private_approval`：飞书私聊审批（支持全员/任一审批 + 超时结单）

## 构建 `.tnpkg`

```bash
cd frontend && npm install --no-package-lock && npm run type-check && npm run test && npm run build
cd .. && python scripts/build_plugin.py --skip-frontend-build
```
