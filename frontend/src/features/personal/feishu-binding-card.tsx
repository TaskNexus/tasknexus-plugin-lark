import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { useEffect, useRef } from 'react'
import { useTranslation } from 'react-i18next'
import { useSearchParams } from 'react-router'
import {
  Alert,
  Avatar,
  Badge,
  Button,
  confirm,
  errorMessage,
  formatDateTime,
  Loading,
  Panel,
  toast,
} from '@tasknexus/plugin-sdk'
import { FEISHU_BIND_STATE_PREFIX } from '@/features/auth/feishu-callback-page'
import {
  feishuApi,
  feishuKeys,
  type FeishuBindingStatus,
} from '@/service/feishu'

function BindingDetails({
  binding,
  busy,
  unbinding,
  bindingAction,
  onBind,
  onUnbind,
}: {
  binding: FeishuBindingStatus
  busy: boolean
  unbinding: boolean
  bindingAction: boolean
  onBind: () => void
  onUnbind: () => void
}) {
  const { t } = useTranslation('feishu')

  if (!binding.bound) {
    return (
      <div className="flex flex-wrap items-center justify-between gap-3">
        <p className="text-text-tertiary system-sm-regular">{t('personal.unboundHint')}</p>
        <Button
          variant="primary"
          loading={bindingAction}
          disabled={busy || binding.configured === false}
          onClick={onBind}
        >
          <span className="icon-[ri--message-3-line] size-4" />
          {t('personal.bind')}
        </Button>
      </div>
    )
  }

  return (
    <div className="flex flex-col gap-4">
      <div className="flex items-center gap-4">
        {binding.feishu_avatar_url ? (
          <img
            src={binding.feishu_avatar_url}
            alt=""
            className="size-11 shrink-0 rounded-full bg-background-section object-cover"
          />
        ) : (
          <Avatar name={binding.feishu_name || 'FS'} size={40} className="size-11" />
        )}
        <div className="min-w-0">
          <div className="truncate text-text-primary system-md-semibold">
            {binding.feishu_name || binding.open_id}
          </div>
          <div className="truncate text-text-tertiary system-xs-regular">{binding.open_id}</div>
        </div>
      </div>
      <dl className="grid grid-cols-[120px_1fr] gap-x-4 gap-y-2 system-xs-regular">
        <dt className="text-text-tertiary">{t('personal.openId')}</dt>
        <dd className="break-all text-text-secondary system-xs-regular">{binding.open_id || '-'}</dd>
        {binding.scope && (
          <>
            <dt className="text-text-tertiary">{t('personal.scope')}</dt>
            <dd className="break-all text-text-secondary">{binding.scope}</dd>
          </>
        )}
        {binding.expires_at && (
          <>
            <dt className="text-text-tertiary">{t('personal.expiresAt')}</dt>
            <dd className="text-text-secondary">{formatDateTime(binding.expires_at)}</dd>
          </>
        )}
        <dt className="text-text-tertiary">{t('personal.updatedAt')}</dt>
        <dd className="text-text-secondary">{formatDateTime(binding.updated_at)}</dd>
      </dl>
      <div className="flex items-center justify-end gap-2 border-t border-divider-subtle pt-3">
        <Button
          size="small"
          tone="destructive"
          disabled={busy}
          loading={unbinding}
          onClick={onUnbind}
        >
          {t('personal.unbind')}
        </Button>
        <Button
          size="small"
          variant="primary"
          loading={bindingAction}
          disabled={busy || binding.configured === false}
          onClick={onBind}
        >
          {t('personal.reauthorize')}
        </Button>
      </div>
    </div>
  )
}

export function FeishuBindingCard() {
  const { t } = useTranslation('feishu')
  const queryClient = useQueryClient()
  const [params, setParams] = useSearchParams()
  const handledRef = useRef(false)
  const accountsQuery = useQuery({
    queryKey: feishuKeys.accounts(),
    queryFn: feishuApi.accounts,
  })

  useEffect(() => {
    if (params.get('feishu') !== 'bound' || handledRef.current) return
    handledRef.current = true
    void queryClient.invalidateQueries({ queryKey: feishuKeys.all })
    const next = new URLSearchParams(params)
    next.delete('feishu')
    setParams(next, { replace: true })
  }, [params, setParams, queryClient])

  const bindMutation = useMutation({
    mutationFn: (projectId?: number | null) =>
      projectId
        ? feishuApi.loginUrl(undefined, projectId)
        : feishuApi.loginUrl(`${FEISHU_BIND_STATE_PREFIX}${Date.now()}`),
    onSuccess: (data) => {
      window.location.href = data.authorize_url
    },
    onError: (error) => {
      toast.error(errorMessage(error))
    },
  })

  const unbindMutation = useMutation({
    mutationFn: (projectId?: number | null) => feishuApi.unbind(projectId),
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: feishuKeys.all })
      toast.success(t('personal.unbindSuccess'))
    },
    onError: (error) => {
      toast.error(errorMessage(error))
    },
  })

  const requestUnbind = async (projectId?: number | null) => {
    const confirmed = await confirm({
      title: t('personal.unbindTitle'),
      description: t('personal.unbindDescription'),
      confirmText: t('personal.unbind'),
    })
    if (confirmed) unbindMutation.mutate(projectId)
  }

  const globalBinding = accountsQuery.data?.global
  const projectBindings = accountsQuery.data?.projects ?? []
  const busy = bindMutation.isPending || bindMutation.isSuccess || unbindMutation.isPending

  return (
    <Panel className="overflow-hidden">
      <div className="flex items-center justify-between gap-3 border-b border-divider-subtle px-5 py-4">
        <div className="flex min-w-0 items-center gap-3">
          <span className="flex size-10 shrink-0 items-center justify-center rounded-xl bg-state-accent-hover text-text-accent">
            <span className="icon-[ri--message-3-fill] size-5" />
          </span>
          <div className="min-w-0">
            <div className="text-text-primary system-md-semibold">{t('personal.title')}</div>
            <div className="text-text-tertiary system-xs-regular">{t('personal.description')}</div>
          </div>
        </div>
        {globalBinding && (
          <Badge size="medium" tone={globalBinding.bound ? 'green' : 'gray'}>
            {globalBinding.bound ? t('personal.bound') : t('personal.unbound')}
          </Badge>
        )}
      </div>

      <div className="flex flex-col gap-5 p-5">
        {accountsQuery.isPending ? (
          <Loading className="min-h-24" />
        ) : accountsQuery.isError ? (
          <Alert tone="error" title={t('personal.loadFailed')}>
            {errorMessage(accountsQuery.error)}
          </Alert>
        ) : (
          <>
            {globalBinding && (
              <div className="flex flex-col gap-3">
                {projectBindings.length > 0 && (
                  <div className="text-text-secondary system-xs-semibold">
                    {t('personal.globalAccount')}
                  </div>
                )}
                <BindingDetails
                  binding={globalBinding}
                  busy={busy}
                  bindingAction={bindMutation.isPending && !bindMutation.variables}
                  unbinding={unbindMutation.isPending && !unbindMutation.variables}
                  onBind={() => bindMutation.mutate(null)}
                  onUnbind={() => void requestUnbind(null)}
                />
              </div>
            )}

            {projectBindings.length > 0 && (
              <div className="flex flex-col gap-3 border-t border-divider-subtle pt-4">
                <div className="text-text-secondary system-xs-semibold">
                  {t('personal.projectAccounts')}
                </div>
                {projectBindings.map((item) => (
                  <div
                    key={item.project_id}
                    className="flex flex-col gap-3 rounded-xl border-[0.5px] border-divider-subtle bg-background-section/50 p-4"
                  >
                    <div className="flex items-center justify-between gap-2">
                      <div className="flex min-w-0 items-center gap-2">
                        <span className="icon-[ri--folder-3-line] size-4 shrink-0 text-text-accent" />
                        <span className="truncate text-text-primary system-sm-semibold">
                          {item.project_name}
                        </span>
                      </div>
                      <Badge
                        size="small"
                        tone={item.bound ? 'green' : item.configured ? 'gray' : 'orange'}
                      >
                        {item.bound
                          ? t('personal.bound')
                          : item.configured
                            ? t('personal.unbound')
                            : t('personal.unconfigured')}
                      </Badge>
                    </div>
                    <BindingDetails
                      binding={item}
                      busy={busy}
                      bindingAction={bindMutation.isPending && bindMutation.variables === item.project_id}
                      unbinding={unbindMutation.isPending && unbindMutation.variables === item.project_id}
                      onBind={() => bindMutation.mutate(item.project_id)}
                      onUnbind={() => void requestUnbind(item.project_id)}
                    />
                  </div>
                ))}
              </div>
            )}
          </>
        )}
      </div>
    </Panel>
  )
}
