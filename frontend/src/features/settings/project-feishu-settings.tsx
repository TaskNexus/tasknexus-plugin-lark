import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'
import {
  Avatar,
  Badge,
  Button,
  ConnectionTestBar,
  copyToClipboard,
  errorMessage,
  Field,
  formatDateTime,
  Input,
  pluginKeys,
  pluginsApi,
  SaveBar,
  SecretField,
  SegmentedControl,
  Select,
  SettingsQueryGuard,
  SettingsSection,
  SettingSwitch,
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
  const [webhookTestResult, setWebhookTestResult] = useState<{
    ok: boolean
    message: string
  } | null>(null)

  const workerStatusQuery = useQuery({
    queryKey: feishuKeys.workerStatus(projectId),
    queryFn: () => feishuApi.workerStatus(projectId),
    enabled: form.override_credentials && form.callback_mode === 'long_connection',
    refetchInterval: 15_000,
  })

  useEffect(() => {
    setInitialized(false)
    setTestResult(null)
    setWebhookTestResult(null)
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
      toast.error(errorMessage(error, t('projectSaveFailed')))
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
      const detail = errorMessage(error, t('testFailed'))
      setTestResult({ ok: false, detail })
      toast.error(detail)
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
      const message = result.message || t('webhookTestSent')
      setWebhookTestResult({ ok: true, message })
      toast.success(message)
    },
    onError: (error) => {
      const message = errorMessage(error, t('webhookTestFailed'))
      setWebhookTestResult({ ok: false, message })
      toast.error(message)
    },
  })

  const saved = configQuery.data?.config
  const worker = workerStatusQuery.data?.worker
  const managedService = workerStatusQuery.data?.managed_service
  const workerTone =
    worker?.status === 'connected'
      ? 'green'
      : worker?.status === 'error'
        ? 'red'
        : worker?.status === 'connecting'
          ? 'accent'
          : 'gray'
  const workerLabel =
    worker?.status === 'connected'
      ? t('workerConnected')
      : worker?.status === 'connecting'
        ? t('workerConnecting')
        : worker?.status === 'error'
          ? t('workerError')
          : worker?.status === 'idle'
            ? t('workerIdle')
            : t('workerStopped')
  const gatewayDriverLabel =
    managedService?.available
      ? managedService.external_override_enabled || managedService.runtime_driver === 'external'
        ? t('gatewayDriverExternal')
        : managedService.runtime_driver === 'k8s'
          ? t('gatewayDriverK8s')
          : managedService.runtime_driver === 'process'
            ? t('gatewayDriverProcess')
            : ''
      : ''

  const origin = typeof window !== 'undefined' ? window.location.origin : ''
  const projectCardCallbackUrl = `${origin}/api/feishu/card-callback/${projectId}/`
  const projectEventsCallbackUrl = `${origin}/api/feishu/events/${projectId}/`

  const copyText = async (value: string) => {
    try {
      await copyToClipboard(value)
      toast.success(t('copied'))
    } catch {
      toast.error(t('copyFailed'))
    }
  }

  const handleReset = () => {
    setForm(baseline)
    setAppSecret('')
    setVerificationToken('')
    setEncryptKey('')
    setWebhookSecret('')
    setTestResult(null)
    setWebhookTestResult(null)
  }

  const connectionStatus = testResult
    ? testResult.ok
      ? 'success'
      : 'error'
    : 'idle'

  const connectionLeading =
    testResult?.ok && testResult.bot ? (
      testResult.bot.avatar_url ? (
        <img
          src={testResult.bot.avatar_url}
          alt=""
          className="size-8 shrink-0 rounded-full object-cover"
        />
      ) : (
        <Avatar name={testResult.bot.app_name || 'Bot'} size={32} />
      )
    ) : undefined

  return (
    <SettingsQueryGuard
      isLoading={configQuery.isPending}
      isError={configQuery.isError}
      error={configQuery.error}
      errorTitle={t('projectLoadFailed')}
      onRetry={() => void configQuery.refetch()}
    >
      <div className="flex flex-col gap-5">
        <div className="grid grid-cols-1 items-start gap-5 xl:grid-cols-2">
        <SettingsSection
          icon="icon-[ri--notification-3-line]"
          iconTone="accent"
          title={t('projectDefaultsTitle')}
          description={t('projectDefaultsDescription')}
        >
          <SettingSwitch
            title={t('defaultNotifyEnabled')}
            description={t('defaultNotifyEnabledHint')}
            checked={form.default_notify_enabled}
            onChange={(checked: boolean) =>
              setForm((current) => ({ ...current, default_notify_enabled: checked }))
            }
          />

          <div className="grid grid-cols-1 gap-4 md:grid-cols-2">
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
          </div>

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

          <SettingSwitch
            title={t('threadAggregation')}
            description={t('threadAggregationHint')}
            checked={form.thread_aggregation_enabled}
            onChange={(checked: boolean) =>
              setForm((current) => ({ ...current, thread_aggregation_enabled: checked }))
            }
          />
        </SettingsSection>

        <SettingsSection
          icon="icon-[ri--robot-2-line]"
          iconTone="neutral"
          title={t('webhookTitle')}
          description={t('webhookDescription')}
        >
          <SettingSwitch
            title={t('webhookEnabled')}
            description={t('webhookEnabledHint')}
            checked={form.webhook_enabled}
            onChange={(checked: boolean) =>
              setForm((current) => ({ ...current, webhook_enabled: checked }))
            }
          />

          {form.webhook_enabled && (
            <>
              <div className="grid grid-cols-1 gap-4 md:grid-cols-2">
                <Field label={t('webhookUrlLabel')}>
                  <Input
                    value={form.webhook_url}
                    placeholder="https://open.feishu.cn/open-apis/bot/v2/hook/..."
                    onChange={(event: React.ChangeEvent<HTMLInputElement>) => {
                      setWebhookTestResult(null)
                      setForm((current) => ({ ...current, webhook_url: event.target.value }))
                    }}
                  />
                </Field>
                <SecretField
                  label={t('webhookSecretLabel')}
                  value={webhookSecret}
                  masked={saved?.webhook_secret ?? ''}
                  configured={saved?.has_webhook_secret}
                  placeholder={saved?.webhook_secret ? undefined : t('webhookSecretPlaceholder')}
                  onChange={(value: string) => {
                    setWebhookTestResult(null)
                    setWebhookSecret(value)
                  }}
                />
              </div>

              <ConnectionTestBar
                status={
                  webhookTestResult ? (webhookTestResult.ok ? 'success' : 'error') : 'idle'
                }
                title={
                  webhookTestResult
                    ? webhookTestResult.ok
                      ? t('webhookTestSent')
                      : t('webhookTestFailed')
                    : t('webhookTestTitle')
                }
                description={
                  webhookTestResult ? webhookTestResult.message : t('webhookTestDescription')
                }
                actionLabel={t('testWebhook')}
                loading={testWebhookMutation.isPending}
                disabled={!form.webhook_url.trim()}
                onTest={() => testWebhookMutation.mutate()}
              />
            </>
          )}
        </SettingsSection>
        </div>

        <SettingsSection
          icon="icon-[ri--key-2-line]"
          iconTone="orange"
          title={t('overrideTitle')}
          description={t('overrideDescription')}
          actions={
            form.override_credentials ? (
              <SegmentedControl
                size="small"
                value={form.domain}
                options={[
                  { value: 'feishu', label: t('domainFeishuShort') },
                  { value: 'lark', label: t('domainLarkShort') },
                ]}
                onChange={(value: FeishuDomain) =>
                  setForm((current) => ({ ...current, domain: value }))
                }
              />
            ) : undefined
          }
        >
          <SettingSwitch
            title={t('overrideEnabled')}
            description={t('overrideEnabledHint')}
            checked={form.override_credentials}
            onChange={(checked: boolean) =>
              setForm((current) => ({ ...current, override_credentials: checked }))
            }
          />

          {form.override_credentials && (
            <>
              <div className="grid grid-cols-1 gap-4 md:grid-cols-2">
                <Field label="App ID">
                  <Input
                    value={form.app_id}
                    placeholder="cli_xxxxxxxxx"
                    onChange={(event: React.ChangeEvent<HTMLInputElement>) =>
                      setForm((current) => ({ ...current, app_id: event.target.value }))
                    }
                  />
                </Field>
                <SecretField
                  label="App Secret"
                  value={appSecret}
                  masked={saved?.app_secret ?? ''}
                  configured={saved?.has_app_secret}
                  placeholder={saved?.app_secret ? undefined : t('projectAppSecretPlaceholder')}
                  onChange={setAppSecret}
                />
                <Field label="Redirect URI" hint={t('redirectUriHint')}>
                  <Input
                    value={form.redirect_uri}
                    placeholder={t('projectRedirectUriPlaceholder')}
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
              </div>

              <div className="flex flex-col gap-4 border-t-[0.5px] border-divider-subtle pt-4">
                <div className="flex flex-wrap items-center justify-between gap-3">
                  <span className="text-text-secondary system-sm-medium">
                    {t('callbackModeLabel')}
                  </span>
                  <SegmentedControl
                    size="small"
                    value={form.callback_mode}
                    options={[
                      { value: 'long_connection', label: t('modeLongConnectionShort') },
                      { value: 'http', label: t('modeHttpShort') },
                    ]}
                    onChange={(value: FeishuCallbackMode) =>
                      setForm((current) => ({ ...current, callback_mode: value }))
                    }
                  />
                </div>

                {form.callback_mode === 'http' ? (
                  <div className="grid grid-cols-1 gap-4 md:grid-cols-2">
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
                    <SecretField
                      label={t('verificationTokenLabel')}
                      value={verificationToken}
                      masked={saved?.verification_token ?? ''}
                      configured={saved?.has_verification_token}
                      placeholder={
                        saved?.verification_token ? undefined : t('optionalPlaceholder')
                      }
                      onChange={setVerificationToken}
                    />
                    <SecretField
                      label={t('encryptKeyLabel')}
                      value={encryptKey}
                      masked={saved?.encrypt_key ?? ''}
                      configured={saved?.has_encrypt_key}
                      placeholder={saved?.encrypt_key ? undefined : t('optionalPlaceholder')}
                      onChange={setEncryptKey}
                    />
                  </div>
                ) : (
                  worker && (
                    <div className="flex flex-wrap items-center gap-2.5 rounded-xl border-[0.5px] border-divider-subtle bg-background-section px-4 py-3 text-text-secondary system-xs-regular">
                      <Badge tone={workerTone}>{workerLabel}</Badge>
                      {gatewayDriverLabel && <Badge tone="accent">{gatewayDriverLabel}</Badge>}
                      {worker.last_heartbeat && (
                        <span className="tabular-nums">
                          {t('lastHeartbeat')}: {formatDateTime(worker.last_heartbeat)}
                        </span>
                      )}
                      {worker.last_error && (
                        <span className="text-text-warning">{worker.last_error}</span>
                      )}
                    </div>
                  )
                )}
              </div>

              <ConnectionTestBar
                status={connectionStatus}
                leading={connectionLeading}
                title={
                  testResult?.ok && testResult.bot
                    ? testResult.bot.app_name || 'Feishu Bot'
                    : testResult && !testResult.ok
                      ? t('testFailed')
                      : t('diagnosticsTitle')
                }
                description={
                  testResult?.ok && testResult.bot
                    ? testResult.bot.open_id
                    : testResult && !testResult.ok
                      ? testResult.detail
                      : t('diagnosticsDescription')
                }
                badge={testResult?.ok && testResult.bot ? t('botReady') : undefined}
                actionLabel={t('testConnection')}
                loading={testConnectionMutation.isPending}
                onTest={() => testConnectionMutation.mutate()}
              />
            </>
          )}
        </SettingsSection>

        <SaveBar
          dirty={dirty}
          loading={saveMutation.isPending}
          label={t('save')}
          disableWhenClean
          onSave={() => saveMutation.mutate()}
          onReset={handleReset}
        />
      </div>
    </SettingsQueryGuard>
  )
}
