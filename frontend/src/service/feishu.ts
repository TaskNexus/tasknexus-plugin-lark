import { useQuery } from '@tanstack/react-query'
import { http, listOf, type Paginated, type TokenPair } from '@tasknexus/plugin-sdk'

export type FeishuGlobalConfig = {
  app_id: string
  app_secret: string
  has_app_secret?: boolean
  redirect_uri: string
  login_enabled: boolean
  callback_mode: 'long_connection' | 'http'
}

export type FeishuWorkerStatusResponse = {
  callback_mode: 'long_connection' | 'http'
  worker: {
    connected: boolean
    status: string
    connected_at: string | null
    last_heartbeat: string | null
    last_error: string
  }
}

export type FeishuBindingStatus = {
  bound: boolean
  open_id?: string
  feishu_name?: string
  feishu_avatar_url?: string
  updated_at?: string | null
}

export type FeishuBoundUser = {
  id: number
  username: string
  first_name?: string | null
  feishu_name?: string | null
  feishu_openid?: string | null
}

export const feishuKeys = {
  all: ['feishu-plugin'] as const,
  loginStatus: () => [...feishuKeys.all, 'login-status'] as const,
  workerStatus: () => [...feishuKeys.all, 'worker-status'] as const,
  bindingStatus: () => [...feishuKeys.all, 'binding-status'] as const,
  boundUsers: () => [...feishuKeys.all, 'bound-users'] as const,
}

export const feishuApi = {
  loginStatus: () =>
    http.get<{ login_enabled: boolean }>('/api/feishu/login-status/').then((response) => response.data),
  workerStatus: () =>
    http.get<FeishuWorkerStatusResponse>('/api/feishu/worker-status/').then((response) => response.data),
  loginUrl: (state?: string) =>
    http
      .get<{ authorize_url: string }>('/api/auth/feishu/login_url/', {
        params: state ? { state } : undefined,
      })
      .then((response) => response.data),
  qrLoginUrl: (state?: string) =>
    http
      .get<{ goto_url: string }>('/api/auth/feishu/qr_login_url/', {
        params: state ? { state } : undefined,
      })
      .then((response) => response.data),
  callback: (code: string) =>
    http
      .get<TokenPair>('/api/auth/feishu/callback/', {
        params: { code },
        ...({ _retry: true } as Record<string, unknown>),
      })
      .then((response) => response.data),
  bindingStatus: () =>
    http.get<FeishuBindingStatus>('/api/auth/feishu/status/').then((response) => response.data),
  bind: (code: string) =>
    http
      .post<{ message: string; feishu_name: string; open_id: string }>('/api/auth/feishu/bind/', {
        code,
      })
      .then((response) => response.data),
  unbind: () => http.post<{ message: string }>('/api/auth/feishu/unbind/').then((response) => response.data),
  boundUsers: () =>
    http
      .get<FeishuBoundUser[] | Paginated<FeishuBoundUser>>('/api/feishu/bound-users/')
      .then((response) => listOf(response.data)),
}

export function useFeishuBoundUsers(enabled = true) {
  return useQuery({
    queryKey: feishuKeys.boundUsers(),
    queryFn: feishuApi.boundUsers,
    enabled,
    staleTime: 60_000,
  })
}
