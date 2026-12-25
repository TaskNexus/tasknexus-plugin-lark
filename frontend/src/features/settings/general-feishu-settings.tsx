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
  SettingsQueryGuard,
  SettingsSection,
  SettingSwitch,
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

  const workerStatusQuery = useQuery({
    queryKey: feishuKeys.workerStatus(),
    queryFn: () => feishuApi.workerStatus(),
    enabled: form.callback_mode === 'long_connection',
    refetchInterval: 15_000,
  })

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
      toast.error(errorMessage(error, t('saveFailed')))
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
      const detail = errorMessage(error, t('testFailed'))
      setTestResult({ ok: false, detail })
      toast.error(detail)
    },
  })

  const sendTestCardMutation = useMutation({
    mutationFn: () => feishuApi.sendTestCard({ target_type: 'self' }),
    onSuccess: (result) => {
      toast.success(result.message || t('testCardSent'))
    },
    onError: (error) => {
      toast.error(errorMessage(error, t('testCardFailed')))
    },
  })

  const savedConfig = configQuery.data?.config
  const maskedSecret = savedConfig?.app_secret ?? ''
  const maskedVerificationToken = savedConfig?.verification_token ?? ''
  const maskedEncryptKey = savedConfig?.encrypt_key ?? ''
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

  const enabledCapabilitiesCount = [
    form.login_enabled,
    form.auto_match_email,
    form.chatops_enabled,
    form.url_preview_enabled,
  ].filter(Boolean).length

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
      toast.error(t('copyFailed'))
    }
  }

  const handleReset = () => {
    setForm(baseline)
    setAppSecret('')
    setVerificationToken('')
    setEncryptKey('')
    setTestResult(null)
  }

  const heartbeatSuffix =
    form.callback_mode === 'long_connection' && worker?.last_heartbeat
      ? `${t('lastHeartbeat')}: ${formatDateTime(worker.last_heartbeat)}`
      : ''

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

  const connectionTitle =
    testResult?.ok && testResult.bot
      ? testResult.bot.app_name || 'Feishu Bot'
      : testResult && !testResult.ok
        ? t('testFailed')
        : t('diagnosticsTitle')

  const connectionDescription =
    testResult?.ok && testResult.bot
      ? [testResult.bot.open_id, heartbeatSuffix].filter(Boolean).join(' · ')
      : testResult && !testResult.ok
        ? testResult.detail
        : [t('diagnosticsDescription'), heartbeatSuffix].filter(Boolean).join(' · ')

  return (
    <SettingsQueryGuard
      isLoading={configQuery.isPending}
      isError={configQuery.isError}
      error={configQuery.error}
      errorTitle={t('loadFailed')}
      onRetry={() => void configQuery.refetch()}
    >
      <div className="flex flex-col gap-5">
        <SettingsSection
          icon="icon-[ri--flashlight-line]"
          iconTone="accent"
          title={t('featuresTitle')}
          description={t('featuresDescription')}
          badge={
            <Badge
              tone={enabledCapabilitiesCount > 0 ? 'accent' : 'gray'}
              className="tabular-nums"
            >
              {`${enabledCapabilitiesCount} / 4`}
            </Badge>
          }
        >
          <div className="grid grid-cols-1 gap-3 md:grid-cols-2 xl:grid-cols-4">
            <SettingSwitch
              title={t('loginEnabled')}
              description={t('loginEnabledHint')}
              checked={form.login_enabled}
              onChange={(checked: boolean) =>
                setForm((current) => ({ ...current, login_enabled: checked }))
              }
            />
            <SettingSwitch
              title={t('autoMatchEmail')}
              description={t('autoMatchEmailHint')}
              checked={form.auto_match_email}
              onChange={(checked: boolean) =>
                setForm((current) => ({ ...current, auto_match_email: checked }))
              }
            />
            <SettingSwitch
              title={t('chatopsEnabled')}
              description={t('chatopsEnabledHint')}
              checked={form.chatops_enabled}
              onChange={(checked: boolean) =>
                setForm((current) => ({ ...current, chatops_enabled: checked }))
              }
            />
            <SettingSwitch
              title={t('urlPreviewEnabled')}
              description={t('urlPreviewEnabledHint')}
              checked={form.url_preview_enabled}
              onChange={(checked: boolean) =>
                setForm((current) => ({ ...current, url_preview_enabled: checked }))
              }
            />
          </div>
        </SettingsSection>

        <div className="grid grid-cols-1 items-start gap-5 xl:grid-cols-12">
        <SettingsSection
          className="xl:col-span-7"
          icon="icon-[ri--key-2-line]"
          iconTone="accent"
          title={t('credentialsTitle')}
          description={t('credentialsDescription')}
          actions={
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
          }
        >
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
              masked={maskedSecret}
              configured={savedConfig?.has_app_secret}
              placeholder={maskedSecret ? undefined : t('appSecretPlaceholder')}
              onChange={setAppSecret}
            />
            <Field label="Redirect URI" hint={t('redirectUriHint')}>
              <Input
                value={form.redirect_uri}
                placeholder="http://your-domain/feishu-callback"
                onChange={(event: React.ChangeEvent<HTMLInputElement>) =>
                  setForm((current) => ({ ...current, redirect_uri: event.target.value }))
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
            <Field
              label={t('oauthScopesLabel')}
              hint={t('oauthScopesHint')}
              className="md:col-span-2"
            >
              <Input
                value={form.oauth_scopes}
                placeholder="contact:user.base:readonly offline_access"
                onChange={(event: React.ChangeEvent<HTMLInputElement>) =>
                  setForm((current) => ({ ...current, oauth_scopes: event.target.value }))
                }
              />
            </Field>
          </div>

          <ConnectionTestBar
            status={connectionStatus}
            leading={connectionLeading}
            title={connectionTitle}
            description={connectionDescription}
            badge={testResult?.ok && testResult.bot ? t('botReady') : undefined}
            actionLabel={t('testConnection')}
            loading={testConnectionMutation.isPending}
            onTest={() => testConnectionMutation.mutate()}
            extraActions={
              <Button
                size="small"
                variant="secondary"
                loading={sendTestCardMutation.isPending}
                onClick={() => sendTestCardMutation.mutate()}
              >
                <span className="icon-[ri--send-plane-line] size-3.5" />
                {t('sendTestCardSelf')}
              </Button>
            }
          />
        </SettingsSection>

        <SettingsSection
          className="xl:col-span-5"
          icon="icon-[ri--webhook-line]"
          iconTone="neutral"
          title={t('callbackTitle')}
          description={t('callbackDescription')}
          actions={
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
          }
        >
          {form.callback_mode === 'long_connection' ? (
            <div className="flex flex-col gap-2 rounded-xl border-[0.5px] border-divider-subtle bg-background-section px-4 py-3 text-text-secondary system-xs-regular">
              <div className="flex flex-wrap items-center gap-2.5">
                {worker ? (
                  <>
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
                  </>
                ) : (
                  <span className="text-text-tertiary">{t('longConnectionHint')}</span>
                )}
              </div>
              {worker && <span className="text-text-tertiary">{t('gatewayManageHint')}</span>}
            </div>
          ) : (
            <div className="grid grid-cols-1 gap-4 md:grid-cols-2">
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
              <SecretField
                label={t('verificationTokenLabel')}
                value={verificationToken}
                masked={maskedVerificationToken}
                configured={savedConfig?.has_verification_token}
                placeholder={
                  maskedVerificationToken ? undefined : t('verificationTokenPlaceholder')
                }
                onChange={setVerificationToken}
              />
              <SecretField
                label={t('encryptKeyLabel')}
                value={encryptKey}
                masked={maskedEncryptKey}
                configured={savedConfig?.has_encrypt_key}
                placeholder={maskedEncryptKey ? undefined : t('encryptKeyPlaceholder')}
                onChange={setEncryptKey}
              />
            </div>
          )}
        </SettingsSection>
        </div>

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
