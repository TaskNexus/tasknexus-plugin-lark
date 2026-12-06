import { buildPluginConfigPath, definePlugin } from '@tasknexus/plugin-sdk'
import { FeishuCallbackPage } from '@/features/auth/feishu-callback-page'
import { FeishuLoginButton } from '@/features/auth/feishu-login-button'
import { FeishuQrLogin } from '@/features/auth/feishu-qr-login'
import { useFeishuLoginStatus } from '@/features/auth/use-feishu-login-status'
import {
  FeishuChatIdInput,
  FeishuChatIdsInput,
} from '@/features/param-control/feishu-chat-id-input'
import {
  FeishuOpenIdInput,
  FeishuUserSelectInput,
} from '@/features/param-control/feishu-open-id-input'
import { FeishuBindingCard } from '@/features/personal/feishu-binding-card'
import { GeneralFeishuSettingsPanel } from '@/features/settings/general-feishu-settings'
import { ProjectFeishuSettingsPanel } from '@/features/settings/project-feishu-settings'
import { FeishuTaskNotifyPanel } from '@/features/task-notify/feishu-notify-panel'
import { feishuLocale, feishuSettingsLocale } from '@/locales'
import { feishuApi, feishuKeys } from '@/service/feishu'
import './style.css'

const feishuPlugin = definePlugin({
  id: 'feishu',
  version: __TASKNEXUS_PLUGIN_VERSION__,
  publicRoutes: [
    {
      path: 'feishu-callback',
      handle: { name: 'feishu-callback' },
      element: <FeishuCallbackPage />,
    },
  ],
  auth: {
    useStatus: useFeishuLoginStatus,
    loginMode: {
      key: 'feishu-qrcode',
      labelKey: 'auth.modeQrcode',
      namespace: 'feishu',
      icon: 'icon-[ri--qr-code-line]',
      component: FeishuQrLogin,
    },
    loginButton: FeishuLoginButton,
  },
  settings: {
    general: [
      {
        key: 'general',
        labelKey: 'nav.general',
        titleKey: 'generalTitle',
        descriptionKey: 'generalDescription',
        namespace: 'feishuSettings',
        icon: 'icon-[ri--message-3-line]',
        wide: true,
        component: GeneralFeishuSettingsPanel,
      },
    ],
    project: [
      {
        key: 'project',
        labelKey: 'nav.project',
        titleKey: 'projectTitle',
        descriptionKey: 'projectDescription',
        namespace: 'feishuSettings',
        icon: 'icon-[ri--message-3-line]',
        group: 'integration',
        wide: true,
        component: ProjectFeishuSettingsPanel,
      },
    ],
  },
  personalIntegrations: [
    {
      key: 'feishu',
      component: FeishuBindingCard,
    },
  ],
  taskCreate: {
    notifyChannel: {
      channelKey: 'feishu',
      labelKey: 'notify.title',
      namespace: 'feishu',
      icon: 'icon-[ri--notification-3-line]',
      getSummary: (value) => {
        if (!value?.enabled) return null
        const rawTargets = Array.isArray(value.targets)
          ? value.targets.map((item) => String(item ?? '').trim()).filter(Boolean)
          : []
        const explicitChats = Array.isArray(value.chat_ids)
          ? value.chat_ids.map((item) => String(item ?? '').trim()).filter(Boolean)
          : []
        const userCount = rawTargets.filter((item) => !item.startsWith('oc_')).length
        const chatCount = new Set([
          ...explicitChats,
          ...rawTargets.filter((item) => item.startsWith('oc_')),
        ]).size
        if (chatCount > 0 && userCount > 0) {
          return `飞书通知 ${userCount} 人 · ${chatCount} 群`
        }
        if (chatCount > 0) {
          return `飞书通知 ${chatCount} 群`
        }
        return `飞书通知 ${userCount} 人`
      },
      component: FeishuTaskNotifyPanel,
    },
  },
  paramControls: [
    {
      type: 'feishu_open_id',
      labelKey: 'paramControl.label',
      namespace: 'feishu',
      supportedValueTypes: ['string'],
      multiValue: true,
      inputComponent: FeishuOpenIdInput,
    },
    {
      type: 'feishu_user',
      labelKey: 'paramControl.userLabel',
      namespace: 'feishu',
      supportedValueTypes: ['string'],
      multiValue: false,
      inputComponent: FeishuUserSelectInput,
    },
    {
      type: 'feishu_chat_id',
      labelKey: 'paramControl.chatLabel',
      namespace: 'feishu',
      supportedValueTypes: ['string'],
      multiValue: false,
      inputComponent: FeishuChatIdInput,
    },
    {
      type: 'feishu_chat_ids',
      labelKey: 'paramControl.chatsLabel',
      namespace: 'feishu',
      supportedValueTypes: ['string'],
      multiValue: true,
      inputComponent: FeishuChatIdsInput,
    },
  ],
  thirdPartyAccounts: [
    {
      key: 'feishu',
      labelKey: 'account.label',
      namespace: 'feishu',
      icon: 'icon-[ri--message-3-line]',
      statusQueryKey: (projectId) => feishuKeys.bindingStatus(projectId),
      fetchBindingStatus: async (projectId) => {
        const status = await feishuApi.bindingStatus(projectId)
        return {
          bound: status.bound === true,
          configured: status.configured !== false,
        }
      },
      configurePath: (projectId) =>
        projectId
          ? buildPluginConfigPath('feishu', { scope: 'project', section: 'project', projectId })
          : buildPluginConfigPath('feishu', { scope: 'general', section: 'general' }),
    },
  ],
  locales: {
    zh: {
      feishu: feishuLocale.zh,
      feishuSettings: feishuSettingsLocale.zh,
    },
    en: {
      feishu: feishuLocale.en,
      feishuSettings: feishuSettingsLocale.en,
    },
  },
})

export default feishuPlugin
