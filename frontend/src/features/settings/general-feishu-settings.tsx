import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'
import {
  Alert,
  Badge,
  Button,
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
import { feishuApi, feishuKeys, type FeishuGlobalConfig } from '@/service/feishu'

const DEFAULT_CONFIG: FeishuGlobalConfig = {
  app_id: '',
  app_secret: '',
  has_app_secret: false,
  redirect_uri: '',
  login_enabled: false,
  callback_mode: 'long_connection',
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
    queryFn: feishuApi.workerStatus,
    refetchInterval: 15_000,
  })

  const [form, setForm] = useState<Omit<FeishuGlobalConfig, 'app_secret' | 'has_app_secret'>>({
    app_id: '',
    redirect_uri: '',
    login_enabled: false,
    callback_mode: 'long_connection',
  })
  const [baseline, setBaseline] = useState(form)
  const [appSecret, setAppSecret] = useState('')
  const [initialized, setInitialized] = useState(false)

  useEffect(() => {
    if (!configQuery.data || initialized) return
    const loaded = { ...DEFAULT_CONFIG, ...configQuery.data.config }
    const next = {
      app_id: loaded.app_id ?? '',
      redirect_uri: loaded.redirect_uri ?? '',
      login_enabled: Boolean(loaded.login_enabled),
      callback_mode: loaded.callback_mode === 'http' ? ('http' as const) : ('long_connection' as const),
    }
    setForm(next)
    setBaseline(next)
    setInitialized(true)
  }, [configQuery.data, initialized])

  const dirty = JSON.stringify(form) !== JSON.stringify(baseline) || appSecret.trim().length > 0

  useEffect(() => {
    onDirtyChange(dirty)
    return () => onDirtyChange(false)
  }, [dirty, onDirtyChange])

  const saveMutation = useMutation({
    mutationFn: () =>
      pluginsApi.updateGlobalConfig('feishu', {
        ...form,
        app_secret: appSecret.trim() || configQuery.data?.config?.app_secret || '',
      }),
    onSuccess: (response) => {
      queryClient.setQueryData(pluginKeys.globalConfig('feishu'), response)
      void queryClient.invalidateQueries({ queryKey: feishuKeys.workerStatus() })
      setAppSecret('')
      setBaseline(form)
      toast.success(t('saved'))
    },
    onError: (error) => {
      toast.error(errorMessage(error, '保存飞书配置失败'))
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

  const maskedSecret = configQuery.data?.config?.app_secret ?? ''
  const worker = workerStatusQuery.data?.worker
  const workerTone =
    worker?.status === 'connected'
      ? 'green'
      : worker?.status === 'error'
        ? 'red'
        : 'gray'
  const workerLabel =
    worker?.status === 'connected'
      ? t('workerConnected')
      : worker?.status === 'error'
        ? t('workerError')
        : worker?.status === 'idle'
          ? t('workerIdle')
          : t('workerStopped')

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
          onChange={(checked: boolean) => setForm((current) => ({ ...current, login_enabled: checked }))}
        />
      </Panel>

      <Panel className="p-5">
        <FieldGroup title={t('credentialsTitle')} description={t('credentialsDescription')}>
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
