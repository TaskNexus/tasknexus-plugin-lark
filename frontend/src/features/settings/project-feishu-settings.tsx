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
  type PluginProjectSettingsSectionProps,
} from '@tasknexus/plugin-sdk'
import { FeishuChatIdsInput } from '@/features/param-control/feishu-chat-id-input'
import { FeishuOpenIdInput } from '@/features/param-control/feishu-open-id-input'
import {
  feishuApi,
  feishuKeys,
  type FeishuCallbackMode,
  type FeishuDomain,
  type FeishuProjectConfig,
  type FeishuTestConnectionResponse,
  type FeishuUrgentMode,
} from '@/service/feishu'

const DEFAULT_PROJECT_CONFIG: FeishuProjectConfig = {
  override_credentials: false,
  domain: 'feishu',
  app_id: '',
  app_secret: '',
  has_app_secret: false,
  redirect_uri: '',
  oauth_scopes: 'contact:user.base:readonly offline_access',
  callback_mode: 'long_connection',
  verification_token: '',
  has_verification_token: false,
  encrypt_key: '',
  has_encrypt_key: false,
  default_notify_enabled: false,
  default_notify_open_ids: [],
  default_notify_chat_ids: [],
  default_urgent_mode: 'none',
  thread_aggregation_enabled: true,
  webhook_enabled: false,
  webhook_url: '',
  webhook_secret: '',
  has_webhook_secret: false,
}

type EditableProjectForm = {
  override_credentials: boolean
  domain: FeishuDomain
  app_id: string
  redirect_uri: string
  oauth_scopes: string
  callback_mode: FeishuCallbackMode
  default_notify_enabled: boolean
  default_notify_open_ids: string[]
  default_notify_chat_ids: string[]
  default_urgent_mode: FeishuUrgentMode
  thread_aggregation_enabled: boolean
  webhook_enabled: boolean
  webhook_url: string
}

export function ProjectFeishuSettingsPanel({
  projectId,
  onDirtyChange,
}: PluginProjectSettingsSectionProps) {
  const { t } = useTranslation('feishuSettings')
  const { t: tFeishu } = useTranslation('feishu')
  const queryClient = useQueryClient()
  const configQuery = useQuery({
    queryKey: pluginKeys.projectConfig(projectId, 'feishu'),
    queryFn: () => pluginsApi.getProjectConfig<FeishuProjectConfig>(projectId, 'feishu'),
  })
  const workerStatusQuery = useQuery({
    queryKey: feishuKeys.workerStatus(projectId),
    queryFn: () => feishuApi.workerStatus(projectId),
    refetchInterval: 15_000,
  })

  const [form, setForm] = useState<EditableProjectForm>({
    override_credentials: false,
    domain: 'feishu',
    app_id: '',
    redirect_uri: '',
    oauth_scopes: DEFAULT_PROJECT_CONFIG.oauth_scopes,
    callback_mode: 'long_connection',
    default_notify_enabled: false,
    default_notify_open_ids: [],
    default_notify_chat_ids: [],
    default_urgent_mode: 'none',
    thread_aggregation_enabled: true,
    webhook_enabled: false,
    webhook_url: '',
  })
  const [baseline, setBaseline] = useState(form)
  const [appSecret, setAppSecret] = useState('')
  const [verificationToken, setVerificationToken] = useState('')
  const [encryptKey, setEncryptKey] = useState('')
  const [webhookSecret, setWebhookSecret] = useState('')
  const [initialized, setInitialized] = useState(false)
  const [testResult, setTestResult] = useState<FeishuTestConnectionResponse | null>(null)

  useEffect(() => {
    setInitialized(false)
    setTestResult(null)
  }, [projectId])

  useEffect(() => {
    if (!configQuery.data || initialized) return
    const loaded = { ...DEFAULT_PROJECT_CONFIG, ...configQuery.data.config }
    const next: EditableProjectForm = {
      override_credentials: Boolean(loaded.override_credentials),
      domain: loaded.domain === 'lark' ? 'lark' : 'feishu',
      app_id: loaded.app_id ?? '',
      redirect_uri: loaded.redirect_uri ?? '',
      oauth_scopes: loaded.oauth_scopes ?? DEFAULT_PROJECT_CONFIG.oauth_scopes,
      callback_mode: loaded.callback_mode === 'http' ? 'http' : 'long_connection',
      default_notify_enabled: Boolean(loaded.default_notify_enabled),
      default_notify_open_ids: Array.isArray(loaded.default_notify_open_ids)
        ? loaded.default_notify_open_ids
        : [],
      default_notify_chat_ids: Array.isArray(loaded.default_notify_chat_ids)
        ? loaded.default_notify_chat_ids
        : [],
      default_urgent_mode:
        loaded.default_urgent_mode === 'app' ||
        loaded.default_urgent_mode === 'sms' ||
        loaded.default_urgent_mode === 'phone'
          ? loaded.default_urgent_mode
          : 'none',
      thread_aggregation_enabled: loaded.thread_aggregation_enabled !== false,
      webhook_enabled: Boolean(loaded.webhook_enabled),
      webhook_url: loaded.webhook_url ?? '',
    }
    setForm(next)
    setBaseline(next)
    setInitialized(true)
  }, [configQuery.data, initialized])

  const dirty =
    JSON.stringify(form) !== JSON.stringify(baseline) ||
    appSecret.trim().length > 0 ||
    verificationToken.trim().length > 0 ||
    encryptKey.trim().length > 0 ||
    webhookSecret.trim().length > 0

  useEffect(() => {
    onDirtyChange(dirty)
    return () => onDirtyChange(false)
  }, [dirty, onDirtyChange])

  const saveMutation = useMutation({
    mutationFn: () =>
      pluginsApi.updateProjectConfig(projectId, 'feishu', {
        ...form,
        app_secret: appSecret.trim() || configQuery.data?.config?.app_secret || '',
        verification_token:
          verificationToken.trim() || configQuery.data?.config?.verification_token || '',
        encrypt_key: encryptKey.trim() || configQuery.data?.config?.encrypt_key || '',
        webhook_secret: webhookSecret.trim() || configQuery.data?.config?.webhook_secret || '',
      }),
    onSuccess: (response) => {
      queryClient.setQueryData(pluginKeys.projectConfig(projectId, 'feishu'), response)
      void queryClient.invalidateQueries({ queryKey: feishuKeys.all })
      setAppSecret('')
      setVerificationToken('')
      setEncryptKey('')
      setWebhookSecret('')
      setBaseline(form)
      toast.success(t('saved'))
    },
    onError: (error) => {
      toast.error(errorMessage(error, '保存项目飞书配置失败'))
    },
  })

  const testConnectionMutation = useMutation({
    mutationFn: () =>
      feishuApi.testConnection({
        project_id: projectId,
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

  const testWebhookMutation = useMutation({
    mutationFn: () =>
      feishuApi.sendTestCard({
        project_id: projectId,
        target_type: 'webhook',
        webhook_url: form.webhook_url,
        webhook_secret: webhookSecret.trim() || undefined,
      }),
    onSuccess: (result) => {
      toast.success(result.message || 'Webhook 测试卡片发送成功')
    },
    onError: (error) => {
      toast.error(errorMessage(error, '发送 Webhook 测试卡片失败'))
    },
  })

  if (configQuery.isPending) {
    return <Loading className="py-12" />
  }

  if (configQuery.isError) {
    return (
      <Alert tone="error" title="加载项目飞书配置失败">
        {errorMessage(configQuery.error)}
      </Alert>
    )
  }

  const saved = configQuery.data?.config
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

  const origin = typeof window !== 'undefined' ? window.location.origin : ''
  const projectCardCallbackUrl = `${origin}/api/feishu/card-callback/${projectId}/`
  const projectEventsCallbackUrl = `${origin}/api/feishu/events/${projectId}/`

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
      <Panel className="p-5">
        <FieldGroup title={t('projectDefaultsTitle')} description={t('projectDefaultsDescription')}>
          <div className="flex items-center justify-between gap-4">
            <div className="flex min-w-0 flex-col gap-0.5">
              <span className="text-text-primary system-sm-medium">
                {t('defaultNotifyEnabled')}
              </span>
              <span className="text-text-tertiary system-xs-regular">
                {t('defaultNotifyEnabledHint')}
              </span>
            </div>
            <Switch
              checked={form.default_notify_enabled}
              onChange={(checked: boolean) =>
                setForm((current) => ({ ...current, default_notify_enabled: checked }))
              }
            />
          </div>

          <Field label={t('defaultNotifyMembers')}>
            <FeishuOpenIdInput
              projectId={projectId}
              value={form.default_notify_open_ids}
              onChange={(next: unknown) =>
                setForm((current) => ({
                  ...current,
                  default_notify_open_ids: Array.isArray(next)
                    ? next.map((item) => String(item).trim()).filter(Boolean)
                    : String(next ?? '')
                        .split(',')
                        .map((item) => item.trim())
                        .filter(Boolean),
                }))
              }
            />
          </Field>

          <Field label={t('defaultNotifyChats')}>
            <FeishuChatIdsInput
              projectId={projectId}
              value={form.default_notify_chat_ids}
              onChange={(next: unknown) =>
                setForm((current) => ({
                  ...current,
                  default_notify_chat_ids: Array.isArray(next)
                    ? next.map((item) => String(item).trim()).filter(Boolean)
                    : String(next ?? '')
                        .split(',')
                        .map((item) => item.trim())
                        .filter(Boolean),
                }))
              }
            />
          </Field>

          <Field label={t('defaultUrgentMode')}>
            <Select
              value={form.default_urgent_mode}
              options={[
                { value: 'none', label: tFeishu('notify.urgentNone') },
                { value: 'app', label: tFeishu('notify.urgentApp') },
                { value: 'sms', label: tFeishu('notify.urgentSms') },
                { value: 'phone', label: tFeishu('notify.urgentPhone') },
              ]}
              onChange={(value: string) =>
                setForm((current) => ({
                  ...current,
                  default_urgent_mode:
                    value === 'app' || value === 'sms' || value === 'phone' ? value : 'none',
                }))
              }
            />
          </Field>

          <div className="flex items-center justify-between gap-4 border-t border-divider-subtle pt-3">
            <div className="flex min-w-0 flex-col gap-0.5">
              <span className="text-text-primary system-sm-medium">{t('threadAggregation')}</span>
              <span className="text-text-tertiary system-xs-regular">
                {t('threadAggregationHint')}
              </span>
            </div>
            <Switch
              checked={form.thread_aggregation_enabled}
              onChange={(checked: boolean) =>
                setForm((current) => ({ ...current, thread_aggregation_enabled: checked }))
              }
            />
          </div>
        </FieldGroup>
      </Panel>

      <Panel className="p-5">
        <FieldGroup title={t('webhookTitle')} description={t('webhookDescription')}>
          <div className="flex items-center justify-between gap-4">
            <div className="flex min-w-0 flex-col gap-0.5">
              <span className="text-text-primary system-sm-medium">{t('webhookEnabled')}</span>
              <span className="text-text-tertiary system-xs-regular">
                {t('webhookEnabledHint')}
              </span>
            </div>
            <Switch
              checked={form.webhook_enabled}
              onChange={(checked: boolean) =>
                setForm((current) => ({ ...current, webhook_enabled: checked }))
              }
            />
          </div>

          {form.webhook_enabled && (
            <>
              <Field label={t('webhookUrlLabel')}>
                <Input
                  value={form.webhook_url}
                  placeholder="https://open.feishu.cn/open-apis/bot/v2/hook/..."
                  onChange={(event: React.ChangeEvent<HTMLInputElement>) =>
                    setForm((current) => ({ ...current, webhook_url: event.target.value }))
                  }
                />
              </Field>
              <Field
                label={t('webhookSecretLabel')}
                hint={
                  saved?.webhook_secret
                    ? `当前已保存密钥：${saved.webhook_secret}（留空保持不变）`
                    : undefined
                }
              >
                <Input
                  type="password"
                  value={webhookSecret}
                  placeholder={saved?.webhook_secret || '可选：自定义群机器人加签密钥'}
                  onChange={(event: React.ChangeEvent<HTMLInputElement>) =>
                    setWebhookSecret(event.target.value)
                  }
                />
              </Field>
              <div>
                <Button
                  variant="secondary"
                  disabled={!form.webhook_url.trim()}
                  loading={testWebhookMutation.isPending}
                  onClick={() => testWebhookMutation.mutate()}
                >
                  <span className="icon-[ri--send-plane-line] size-4" />
                  {t('testWebhook')}
                </Button>
              </div>
            </>
          )}
        </FieldGroup>
      </Panel>

      <Panel className="p-5">
        <FieldGroup title={t('overrideTitle')} description={t('overrideDescription')}>
          <div className="flex items-center justify-between gap-4">
            <div className="flex min-w-0 flex-col gap-0.5">
              <span className="text-text-primary system-sm-medium">{t('overrideEnabled')}</span>
              <span className="text-text-tertiary system-xs-regular">
                {t('overrideEnabledHint')}
              </span>
            </div>
            <Switch
              checked={form.override_credentials}
              onChange={(checked: boolean) =>
                setForm((current) => ({ ...current, override_credentials: checked }))
              }
            />
          </div>

          {form.override_credentials && (
            <>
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
                hint={
                  saved?.app_secret
                    ? `当前已保存密钥：${saved.app_secret}（留空保持不变）`
                    : undefined
                }
              >
                <Input
                  type="password"
                  value={appSecret}
                  placeholder={saved?.app_secret || '输入项目专属飞书应用 App Secret'}
                  onChange={(event: React.ChangeEvent<HTMLInputElement>) =>
                    setAppSecret(event.target.value)
                  }
                />
              </Field>
              <Field label="Redirect URI" hint={t('redirectUriHint')}>
                <Input
                  value={form.redirect_uri}
                  placeholder="留空则沿用平台默认 Redirect URI"
                  onChange={(event: React.ChangeEvent<HTMLInputElement>) =>
                    setForm((current) => ({ ...current, redirect_uri: event.target.value }))
                  }
                />
              </Field>
              <Field label={t('oauthScopesLabel')} hint={t('oauthScopesHint')}>
                <Input
                  value={form.oauth_scopes}
                  onChange={(event: React.ChangeEvent<HTMLInputElement>) =>
                    setForm((current) => ({ ...current, oauth_scopes: event.target.value }))
                  }
                />
              </Field>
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
                      <Input value={projectCardCallbackUrl} readOnly className="flex-1" />
                      <Button
                        variant="secondary"
                        onClick={() => void copyText(projectCardCallbackUrl)}
                      >
                        <span className="icon-[ri--file-copy-line] size-4" />
                        {t('copyUrl')}
                      </Button>
                    </div>
                  </Field>
                  <Field label={t('eventsCallbackUrlLabel')}>
                    <div className="flex items-center gap-2">
                      <Input value={projectEventsCallbackUrl} readOnly className="flex-1" />
                      <Button
                        variant="secondary"
                        onClick={() => void copyText(projectEventsCallbackUrl)}
                      >
                        <span className="icon-[ri--file-copy-line] size-4" />
                        {t('copyUrl')}
                      </Button>
                    </div>
                  </Field>
                  <Field label={t('verificationTokenLabel')}>
                    <Input
                      type="password"
                      value={verificationToken}
                      placeholder={saved?.verification_token || '可选'}
                      onChange={(event: React.ChangeEvent<HTMLInputElement>) =>
                        setVerificationToken(event.target.value)
                      }
                    />
                  </Field>
                  <Field label={t('encryptKeyLabel')}>
                    <Input
                      type="password"
                      value={encryptKey}
                      placeholder={saved?.encrypt_key || '可选'}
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

              <div className="flex flex-wrap items-center gap-2">
                <Button
                  variant="secondary"
                  loading={testConnectionMutation.isPending}
                  onClick={() => testConnectionMutation.mutate()}
                >
                  <span className="icon-[ri--plug-line] size-4" />
                  {t('testConnection')}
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
            </>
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
