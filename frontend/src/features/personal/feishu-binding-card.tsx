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
import { feishuApi, feishuKeys, type FeishuBindingStatus } from '@/service/feishu'

export function FeishuBindingCard() {
  const { t } = useTranslation('feishu')
  const queryClient = useQueryClient()
  const [params, setParams] = useSearchParams()
  const handledRef = useRef(false)
  const statusQuery = useQuery({
    queryKey: feishuKeys.bindingStatus(),
    queryFn: feishuApi.bindingStatus,
  })

  useEffect(() => {
    if (params.get('feishu') !== 'bound' || handledRef.current) return
    handledRef.current = true
    void queryClient.invalidateQueries({ queryKey: feishuKeys.bindingStatus() })
    const next = new URLSearchParams(params)
    next.delete('feishu')
    setParams(next, { replace: true })
  }, [params, setParams, queryClient])

  const bindMutation = useMutation({
    mutationFn: () => feishuApi.loginUrl(`${FEISHU_BIND_STATE_PREFIX}${Date.now()}`),
    onSuccess: (data) => {
      window.location.href = data.authorize_url
    },
    onError: (error) => {
      toast.error(errorMessage(error))
    },
  })

  const unbindMutation = useMutation({
    mutationFn: feishuApi.unbind,
    onSuccess: () => {
      queryClient.setQueryData<FeishuBindingStatus>(feishuKeys.bindingStatus(), { bound: false })
      toast.success(t('personal.unbindSuccess'))
    },
    onError: (error) => {
      toast.error(errorMessage(error))
    },
  })

  const binding = statusQuery.data
  const busy = bindMutation.isPending || bindMutation.isSuccess || unbindMutation.isPending

  const requestUnbind = async () => {
    const confirmed = await confirm({
      title: t('personal.unbindTitle'),
      description: t('personal.unbindDescription'),
      confirmText: t('personal.unbind'),
    })
    if (confirmed) unbindMutation.mutate()
  }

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
        {binding && (
          <Badge size="medium" tone={binding.bound ? 'green' : 'gray'}>
            {binding.bound ? t('personal.bound') : t('personal.unbound')}
          </Badge>
        )}
      </div>
      <div className="p-5">
        {statusQuery.isPending ? (
          <Loading className="min-h-24" />
        ) : statusQuery.isError ? (
          <Alert tone="error" title={t('personal.loadFailed')}>
            {errorMessage(statusQuery.error)}
          </Alert>
        ) : binding?.bound ? (
          <div className="flex flex-col gap-5">
            <div className="flex items-center gap-4">
              {binding.feishu_avatar_url ? (
                <img
                  src={binding.feishu_avatar_url}
                  alt=""
                  className="size-12 shrink-0 rounded-full bg-background-section object-cover"
                />
              ) : (
                <Avatar name={binding.feishu_name || 'FS'} size={40} className="size-12" />
              )}
              <div className="min-w-0">
                <div className="truncate text-text-primary system-md-semibold">
                  {binding.feishu_name || binding.open_id}
                </div>
                <div className="truncate text-text-tertiary code-xs-regular">{binding.open_id}</div>
              </div>
            </div>
            <dl className="grid grid-cols-[120px_1fr] gap-x-4 gap-y-3 system-sm-regular">
              <dt className="text-text-tertiary">{t('personal.openId')}</dt>
              <dd className="break-all text-text-secondary code-xs-regular">{binding.open_id || '-'}</dd>
              <dt className="text-text-tertiary">{t('personal.updatedAt')}</dt>
              <dd className="text-text-secondary">{formatDateTime(binding.updated_at)}</dd>
            </dl>
            <div className="flex items-center justify-end gap-2 border-t border-divider-subtle pt-4">
              <Button
                tone="destructive"
                disabled={busy}
                loading={unbindMutation.isPending}
                onClick={requestUnbind}
              >
                {t('personal.unbind')}
              </Button>
              <Button
                variant="primary"
                loading={bindMutation.isPending || bindMutation.isSuccess}
                disabled={busy}
                onClick={() => bindMutation.mutate()}
              >
                {t('personal.reauthorize')}
              </Button>
            </div>
          </div>
        ) : (
          <div className="flex flex-col gap-5">
            <p className="text-text-tertiary system-sm-regular">{t('personal.unboundHint')}</p>
            <div className="flex justify-end">
              <Button
                variant="primary"
                loading={bindMutation.isPending || bindMutation.isSuccess}
                disabled={busy}
                onClick={() => bindMutation.mutate()}
              >
                <span className="icon-[ri--message-3-line] size-4" />
                {t('personal.bind')}
              </Button>
            </div>
          </div>
        )}
      </div>
    </Panel>
  )
}
