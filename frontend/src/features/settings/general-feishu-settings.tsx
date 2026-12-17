import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'
import {
  Alert,
  Avatar,
  Badge,
  Button,
  copyToClipboard,
  errorMessage,
  Field,
  FieldGroup,
  formatDateTime,
  Input,
  Loading,
  Panel,
  pluginKeys,
  pluginsApi,
  Select,
  Switch,
  toast,
  type PluginGeneralSettingsSectionProps,
} from '@tasknexus/plugin-sdk'
import {
  feishuApi,
  feishuKeys,
  type FeishuCallbackMode,
  type FeishuDomain,
  type FeishuGlobalConfig,
  type FeishuTestConnectionResponse,
} from '@/service/feishu'

const DEFAULT_CONFIG: FeishuGlobalConfig = {
  domain: 'feishu',
  app_id: '',
  app_secret: '',
  has_app_secret: false,
  redirect_uri: '',
  oauth_scopes: 'contact:user.base:readonly offline_access',
  site_url: '',
  login_enabled: false,
  callback_mode: 'long_connection',
  auto_match_email: true,
  url_preview_enabled: true,
  chatops_enabled: true,
  verification_token: '',
  has_verification_token: false,
  encrypt_key: '',
  has_encrypt_key: false,
}

type EditableGlobalForm = {
  domain: FeishuDomain
  app_id: string
  redirect_uri: string
  oauth_scopes: string
  site_url: string
  login_enabled: boolean
  callback_mode: FeishuCallbackMode
  auto_match_email: boolean
  url_preview_enabled: boolean
  chatops_enabled: boolean
}

export function GeneralFeishuSettingsPanel({ onDirtyChange }: PluginGeneralSettingsSectionProps) {
  const { t } = useTranslation('feishuSettings')
  const queryClient = useQueryClient()
  const configQuery = useQuery({
    queryKey: pluginKeys.globalConfig('feishu'),
    queryFn: () => pluginsApi.getGlobalConfig<FeishuGlobalConfig>('feishu'),
  })
  const workerStatusQuery = useQuery({
    queryKey: feishuKeys.workerStatus(),
    queryFn: () => feishuApi.workerStatus(),
    refetchInterval: 15_000,
  })

  const [form, setForm] = useState<EditableGlobalForm>({
    domain: 'feishu',
    app_id: '',
    redirect_uri: '',
    oauth_scopes: DEFAULT_CONFIG.oauth_scopes,
    site_url: '',
    login_enabled: false,
    callback_mode: 'long_connection',
    auto_match_email: true,
    url_preview_enabled: true,
    chatops_enabled: true,
  })
  const [baseline, setBaseline] = useState(form)
  const [appSecret, setAppSecret] = useState('')
  const [verificationToken, setVerificationToken] = useState('')
  const [encryptKey, setEncryptKey] = useState('')
  const [initialized, setInitialized] = useState(false)
  const [testResult, setTestResult] = useState<FeishuTestConnectionResponse | null>(null)

  useEffect(() => {
    if (!configQuery.data || initialized) return
    const loaded = { ...DEFAULT_CONFIG, ...configQuery.data.config }
    const next: EditableGlobalForm = {
      domain: loaded.domain === 'lark' ? 'lark' : 'feishu',
      app_id: loaded.app_id ?? '',
      redirect_uri: loaded.redirect_uri ?? '',
      oauth_scopes: loaded.oauth_scopes ?? DEFAULT_CONFIG.oauth_scopes,
      site_url: loaded.site_url ?? '',
      login_enabled: Boolean(loaded.login_enabled),
      callback_mode: loaded.callback_mode === 'http' ? 'http' : 'long_connection',
      auto_match_email: loaded.auto_match_email !== false,
      url_preview_enabled: loaded.url_preview_enabled !== false,
      chatops_enabled: loaded.chatops_enabled !== false,
    }
    setForm(next)
    setBaseline(next)
    setInitialized(true)
  }, [configQuery.data, initialized])

  const dirty =
    JSON.stringify(form) !== JSON.stringify(baseline) ||
    appSecret.trim().length > 0 ||
    verificationToken.trim().length > 0 ||
    encryptKey.trim().length > 0

  useEffect(() => {
    onDirtyChange(dirty)
    return () => onDirtyChange(false)
  }, [dirty, onDirtyChange])

  const saveMutation = useMutation({
    mutationFn: () =>
      pluginsApi.updateGlobalConfig('feishu', {
        ...form,
        app_secret: appSecret.trim() || configQuery.data?.config?.app_secret || '',
        verification_token:
          verificationToken.trim() || configQuery.data?.config?.verification_token || '',
        encrypt_key: encryptKey.trim() || configQuery.data?.config?.encrypt_key || '',
      }),
    onSuccess: (response) => {
      queryClient.setQueryData(pluginKeys.globalConfig('feishu'), response)
      void queryClient.invalidateQueries({ queryKey: feishuKeys.workerStatus() })
      setAppSecret('')
      setVerificationToken('')
      setEncryptKey('')
      setBaseline(form)
      toast.success(t('saved'))
    },
    onError: (error) => {
      toast.error(errorMessage(error, '保存飞书配置失败'))
    },
  })

  const testConnectionMutation = useMutation({
    mutationFn: () =>
      feishuApi.testConnection({
        domain: form.domain,
        app_id: form.app_id,
        app_secret: appSecret.trim() || undefined,
      }),
    onSuccess: (result) => {
      setTestResult(result)
      toast.success(t('testPassed'))
    },
    onError: (error) => {
      setTestResult({ ok: false, detail: errorMessage(error, '连通性测试失败') })
      toast.error(errorMessage(error, '连通性测试失败'))
    },
  })

  const sendTestCardMutation = useMutation({
    mutationFn: () => feishuApi.sendTestCard({ target_type: 'self' }),
    onSuccess: (result) => {
      toast.success(result.message || '测试卡片发送成功')
    },
    onError: (error) => {
      toast.error(errorMessage(error, '发送测试卡片失败'))
    },
  })

  if (configQuery.isPending) {
    return <Loading className="py-12" />
  }

  if (configQuery.isError) {
    return (
      <Alert tone="error" title="加载飞书配置失败">
        {errorMessage(configQuery.error)}
      </Alert>
    )
  }

  const savedConfig = configQuery.data?.config
  const maskedSecret = savedConfig?.app_secret ?? ''
  const maskedVerificationToken = savedConfig?.verification_token ?? ''
  const maskedEncryptKey = savedConfig?.encrypt_key ?? ''
  const worker = workerStatusQuery.data?.worker
  const workerTone =
    worker?.status === 'connected' ? 'green' : worker?.status === 'error' ? 'red' : 'gray'
  const workerLabel =
    worker?.status === 'connected'
      ? t('workerConnected')
      : worker?.status === 'error'
        ? t('workerError')
        : worker?.status === 'idle'
          ? t('workerIdle')
          : t('workerStopped')

  const origin =
    form.site_url.trim().replace(/\/+$/, '') ||
    (typeof window !== 'undefined' ? window.location.origin : '')
  const cardCallbackUrl = `${origin}/api/feishu/card-callback/`
  const eventsCallbackUrl = `${origin}/api/feishu/events/`

  const copyText = async (value: string) => {
    try {
      await copyToClipboard(value)
      toast.success(t('copied'))
    } catch {
      toast.error('复制失败，请手动复制')
    }
  }

  return (
    <div className="flex flex-col gap-6 pb-8">
      <Panel className="flex items-center justify-between gap-4 p-5">
        <div className="flex min-w-0 flex-col gap-0.5">
          <span className="text-text-primary system-md-semibold">{t('loginEnabled')}</span>
          <span className="text-text-tertiary system-xs-regular">{t('loginEnabledHint')}</span>
        </div>
        <Switch
          size="lg"
          checked={form.login_enabled}
          onChange={(checked: boolean) =>
            setForm((current) => ({ ...current, login_enabled: checked }))
          }
        />
      </Panel>

      <Panel className="p-5">
        <FieldGroup title={t('credentialsTitle')} description={t('credentialsDescription')}>
          <Field label={t('domainLabel')}>
            <Select
              value={form.domain}
              options={[
                { value: 'feishu', label: t('domainFeishu') },
                { value: 'lark', label: t('domainLark') },
              ]}
              onChange={(value: string) =>
                setForm((current) => ({
                  ...current,
                  domain: value === 'lark' ? 'lark' : 'feishu',
                }))
              }
            />
          </Field>
          <Field label="App ID">
            <Input
              value={form.app_id}
              placeholder="cli_xxxxxxxxx"
              onChange={(event: React.ChangeEvent<HTMLInputElement>) =>
                setForm((current) => ({ ...current, app_id: event.target.value }))
              }
            />
          </Field>
          <Field
            label="App Secret"
            hint={maskedSecret ? `当前已保存密钥：${maskedSecret}（留空保持不变）` : undefined}
          >
            <Input
              type="password"
              value={appSecret}
              placeholder={maskedSecret || '输入飞书应用 App Secret'}
              onChange={(event: React.ChangeEvent<HTMLInputElement>) =>
                setAppSecret(event.target.value)
              }
            />
          </Field>
          <Field label="Redirect URI" hint={t('redirectUriHint')}>
            <Input
              value={form.redirect_uri}
              placeholder="http://your-domain/feishu-callback"
              onChange={(event: React.ChangeEvent<HTMLInputElement>) =>
                setForm((current) => ({ ...current, redirect_uri: event.target.value }))
              }
            />
          </Field>
          <Field label={t('oauthScopesLabel')} hint={t('oauthScopesHint')}>
            <Input
              value={form.oauth_scopes}
              placeholder="contact:user.base:readonly offline_access"
              onChange={(event: React.ChangeEvent<HTMLInputElement>) =>
                setForm((current) => ({ ...current, oauth_scopes: event.target.value }))
              }
            />
          </Field>
          <Field label={t('siteUrlLabel')} hint={t('siteUrlHint')}>
            <Input
              value={form.site_url}
              placeholder="https://tasknexus.example.com"
              onChange={(event: React.ChangeEvent<HTMLInputElement>) =>
                setForm((current) => ({ ...current, site_url: event.target.value }))
              }
            />
          </Field>
        </FieldGroup>
      </Panel>

      <Panel className="p-5">
        <FieldGroup title={t('featuresTitle')} description={t('featuresDescription')}>
          <div className="flex items-center justify-between gap-4 py-1">
            <div className="flex min-w-0 flex-col gap-0.5">
              <span className="text-text-primary system-sm-medium">{t('autoMatchEmail')}</span>
              <span className="text-text-tertiary system-xs-regular">
                {t('autoMatchEmailHint')}
              </span>
            </div>
            <Switch
              checked={form.auto_match_email}
              onChange={(checked: boolean) =>
                setForm((current) => ({ ...current, auto_match_email: checked }))
              }
            />
          </div>
          <div className="flex items-center justify-between gap-4 border-t border-divider-subtle pt-3">
            <div className="flex min-w-0 flex-col gap-0.5">
              <span className="text-text-primary system-sm-medium">{t('urlPreviewEnabled')}</span>
              <span className="text-text-tertiary system-xs-regular">
                {t('urlPreviewEnabledHint')}
              </span>
            </div>
            <Switch
              checked={form.url_preview_enabled}
              onChange={(checked: boolean) =>
                setForm((current) => ({ ...current, url_preview_enabled: checked }))
              }
            />
          </div>
          <div className="flex items-center justify-between gap-4 border-t border-divider-subtle pt-3">
            <div className="flex min-w-0 flex-col gap-0.5">
              <span className="text-text-primary system-sm-medium">{t('chatopsEnabled')}</span>
              <span className="text-text-tertiary system-xs-regular">
                {t('chatopsEnabledHint')}
              </span>
            </div>
            <Switch
              checked={form.chatops_enabled}
              onChange={(checked: boolean) =>
                setForm((current) => ({ ...current, chatops_enabled: checked }))
              }
            />
          </div>
        </FieldGroup>
      </Panel>

      <Panel className="p-5">
        <FieldGroup title={t('callbackTitle')} description={t('callbackDescription')}>
          <Field label={t('callbackModeLabel')}>
            <Select
              value={form.callback_mode}
              options={[
                { value: 'long_connection', label: t('modeLongConnection') },
                { value: 'http', label: t('modeHttp') },
              ]}
              onChange={(value: string) =>
                setForm((current) => ({
                  ...current,
                  callback_mode: value === 'http' ? 'http' : 'long_connection',
                }))
              }
            />
          </Field>

          {form.callback_mode === 'http' && (
            <>
              <Field label={t('cardCallbackUrlLabel')}>
                <div className="flex items-center gap-2">
                  <Input value={cardCallbackUrl} readOnly className="flex-1" />
                  <Button variant="secondary" onClick={() => void copyText(cardCallbackUrl)}>
                    <span className="icon-[ri--file-copy-line] size-4" />
                    {t('copyUrl')}
                  </Button>
                </div>
              </Field>
              <Field label={t('eventsCallbackUrlLabel')}>
                <div className="flex items-center gap-2">
                  <Input value={eventsCallbackUrl} readOnly className="flex-1" />
                  <Button variant="secondary" onClick={() => void copyText(eventsCallbackUrl)}>
                    <span className="icon-[ri--file-copy-line] size-4" />
                    {t('copyUrl')}
                  </Button>
                </div>
              </Field>
              <Field
                label={t('verificationTokenLabel')}
                hint={
                  maskedVerificationToken
                    ? `当前已保存：${maskedVerificationToken}（留空保持不变）`
                    : undefined
                }
              >
                <Input
                  type="password"
                  value={verificationToken}
                  placeholder={maskedVerificationToken || '输入飞书事件订阅 Verification Token'}
                  onChange={(event: React.ChangeEvent<HTMLInputElement>) =>
                    setVerificationToken(event.target.value)
                  }
                />
              </Field>
              <Field
                label={t('encryptKeyLabel')}
                hint={
                  maskedEncryptKey ? `当前已保存：${maskedEncryptKey}（留空保持不变）` : undefined
                }
              >
                <Input
                  type="password"
                  value={encryptKey}
                  placeholder={maskedEncryptKey || '输入飞书回调 Encrypt Key'}
                  onChange={(event: React.ChangeEvent<HTMLInputElement>) =>
                    setEncryptKey(event.target.value)
                  }
                />
              </Field>
            </>
          )}

          {worker && (
            <div className="flex flex-wrap items-center gap-3 rounded-lg bg-background-section px-3.5 py-2.5 text-text-secondary system-xs-regular">
              <Badge tone={workerTone}>{workerLabel}</Badge>
              {worker.last_heartbeat && (
                <span>
                  {t('lastHeartbeat')}: {formatDateTime(worker.last_heartbeat)}
                </span>
              )}
              {worker.last_error && (
                <span className="text-text-warning">{worker.last_error}</span>
              )}
            </div>
          )}
        </FieldGroup>
      </Panel>

      <Panel className="p-5">
        <FieldGroup title={t('diagnosticsTitle')} description={t('diagnosticsDescription')}>
          <div className="flex flex-wrap items-center gap-2">
            <Button
              variant="secondary"
              loading={testConnectionMutation.isPending}
              onClick={() => testConnectionMutation.mutate()}
            >
              <span className="icon-[ri--plug-line] size-4" />
              {t('testConnection')}
            </Button>
            <Button
              variant="secondary"
              loading={sendTestCardMutation.isPending}
              onClick={() => sendTestCardMutation.mutate()}
            >
              <span className="icon-[ri--send-plane-line] size-4" />
              {t('sendTestCardSelf')}
            </Button>
          </div>
          {testResult?.ok && testResult.bot && (
            <div className="flex items-center gap-3 rounded-lg bg-background-section px-3.5 py-2.5">
              {testResult.bot.avatar_url ? (
                <img
                  src={testResult.bot.avatar_url}
                  alt=""
                  className="size-8 rounded-full object-cover"
                />
              ) : (
                <Avatar name={testResult.bot.app_name || 'Bot'} size={32} />
              )}
              <div className="min-w-0 flex-1">
                <div className="truncate text-text-primary system-sm-semibold">
                  {testResult.bot.app_name || 'Feishu Bot'}
                </div>
                <div className="truncate text-text-tertiary system-xs-regular">
                  {testResult.bot.open_id}
                </div>
              </div>
              <Badge tone="green">{t('botReady')}</Badge>
            </div>
          )}
          {testResult && !testResult.ok && (
            <Alert tone="error">{testResult.detail}</Alert>
          )}
        </FieldGroup>
      </Panel>

      <div className="flex justify-end">
        <Button
          variant="primary"
          disabled={!dirty}
          loading={saveMutation.isPending}
          onClick={() => saveMutation.mutate()}
        >
          {t('save')}
        </Button>
      </div>
    </div>
  )
}
