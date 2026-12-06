# TaskNexus Lark / Feishu Plugin (`tasknexus-plugin-lark`)

官方飞书 / Lark 集成插件（`plugin_id: feishu`），基于 TaskNexus Plugin SDK v2.5.0 构建，提供完整研发协作能力：

- **双层配置与多域名**：支持飞书国内版（`open.feishu.cn`）与 Lark 国际版（`open.larksuite.com`）；支持项目级配置默认通知成员/群聊、消息话题聚合、异常加急级别、自定义群机器人 Webhook 以及按需独立覆盖项目专属飞书应用凭证。
- **配置诊断与安全回调**：支持一键凭证连通性测试（拉取机器人头像/名称）与发送测试卡片；HTTP 回调支持 AES-256-CBC 解密、`X-Lark-Signature` 防重放验签与 `Verification Token` 校验；多应用内置长连接守护自动维护全局与独立项目建连。
- **成员/群聊参数控件与免绑匹配**：提供 `feishu_open_id`（成员多选）、`feishu_user`（成员单选）、`feishu_chat_id`（群聊单选）、`feishu_chat_ids`（群聊多选）4 类控件，合并绑定成员、邮箱自动匹配（`contact/v3/users/batch_get_id`）及可见通讯录，群聊支持机器人进退群缓存自刷新与客户端直达 AppLink。
- **Card JSON 2.0 交互闭环**：任务终态、节点失败人工介入（折叠错误摘要 + 权限受控的重试/跳过/终止按钮）与内置 `manual_approval` 人工确认卡点（卡片内填写审批备注直接放行/驳回），支持同任务 `reply_in_thread` 话题聚合与 `urgent_app` / `sms` / `phone` 异常加急。
- **链接预览、ChatOps、文件推送与官方审批 V4**：内置 `url.preview.get` 权限校验任务预览卡、私聊/`@机器人` 指令与菜单（`/running`、`/pending`、`/task`、`/run`）、30MB 文件与图片上传推送以及 `approval/v4` 官方审批实例封装。
- **第三方授权、跨插件服务与 MCP 工具**：加密存储并自动刷新用户 OAuth Token，注册 `PluginThirdPartyAccountProvider` 注入 `AUTH_FEISHU_*` 与 `FEISHU_BASE_URL`，开放 `feishu.messaging` / `feishu.oauth` / `feishu.approval` 跨插件服务与 7 个 MCP 工具。

## 构建 `.tnpkg`

```bash
cd frontend && npm install --no-package-lock && npm run type-check && npm run test && npm run build
cd .. && python ../ops/plugins/build_plugin.py . --skip-frontend-build
```
