import { definePlugin } from '@tasknexus/plugin-sdk'
import { FeishuCallbackPage } from '@/features/auth/feishu-callback-page'
import { FeishuLoginButton } from '@/features/auth/feishu-login-button'
import { FeishuQrLogin } from '@/features/auth/feishu-qr-login'
import { useFeishuLoginStatus } from '@/features/auth/use-feishu-login-status'
import { FeishuOpenIdInput } from '@/features/param-control/feishu-open-id-input'
import { FeishuBindingCard } from '@/features/personal/feishu-binding-card'
import { GeneralFeishuSettingsPanel } from '@/features/settings/general-feishu-settings'
import { FeishuTaskNotifyPanel } from '@/features/task-notify/feishu-notify-panel'
import { feishuLocale, feishuSettingsLocale } from '@/locales'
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
        const count = Array.isArray(value.targets) ? value.targets.length : 0
        return `飞书通知 ${count} 人`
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
