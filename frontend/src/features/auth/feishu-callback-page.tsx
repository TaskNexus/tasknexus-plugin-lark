import { useEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { useNavigate, useSearchParams } from 'react-router'
import { AuthStatus, errorMessage, toast, useAuthStore } from '@tasknexus/plugin-sdk'
import { feishuApi } from '@/service/feishu'

export const FEISHU_BIND_STATE_PREFIX = 'bind:'
export const FEISHU_SERVER_BIND_STATE_PREFIX = 'feishu_bind:'

export function FeishuCallbackPage() {
  const { t } = useTranslation('feishu')
  const navigate = useNavigate()
  const [params] = useSearchParams()
  const code = params.get('code')
  const state = params.get('state') || ''
  const [failed, setFailed] = useState(!code)
  const started = useRef(false)

  useEffect(() => {
    if (!code || started.current) return
    started.current = true

    const isBindState =
      state.startsWith(FEISHU_BIND_STATE_PREFIX) ||
      state.startsWith(FEISHU_SERVER_BIND_STATE_PREFIX)
    if (isBindState) {
      feishuApi.bind(code, state).then(
        async () => {
          await useAuthStore.getState().fetchUser().catch(() => null)
          toast.success(t('auth.bindSuccess'))
          navigate('/?settings=integrations&feishu=bound', { replace: true })
        },
        (error) => {
          setFailed(true)
          toast.error(t('auth.callbackFailed'), errorMessage(error))
          navigate('/?settings=integrations', { replace: true })
        },
      )
      return
    }

    feishuApi
      .callback(code)
      .then((tokens) => useAuthStore.getState().establishSession(tokens))
      .then(
        () => navigate('/', { replace: true }),
        (error) => {
          setFailed(true)
          toast.error(t('auth.callbackFailed'), errorMessage(error))
          navigate('/login', { replace: true })
        },
      )
  }, [code, state, navigate, t])

  if (failed) {
    return (
      <AuthStatus
        tone="error"
        title={t('auth.callbackFailedTitle')}
        description={code ? t('auth.callbackFailed') : t('auth.callbackMissingCode')}
        action={{ label: t('auth.backToLogin'), to: '/login' }}
      />
    )
  }

  return <AuthStatus tone="loading" title={t('auth.callbackLoading')} />
}
