import { useQuery } from '@tanstack/react-query'
import { http, listOf, type Paginated, type TokenPair } from '@tasknexus/plugin-sdk'

export type FeishuDomain = 'feishu' | 'lark'
export type FeishuCallbackMode = 'long_connection' | 'http'
export type FeishuUrgentMode = 'none' | 'app' | 'sms' | 'phone'

export type FeishuGlobalConfig = {
  domain: FeishuDomain
  app_id: string
  app_secret: string
  has_app_secret?: boolean
  redirect_uri: string
  oauth_scopes: string
  site_url: string
  login_enabled: boolean
  callback_mode: FeishuCallbackMode
  auto_match_email: boolean
  url_preview_enabled: boolean
  chatops_enabled: boolean
  verification_token?: string
  has_verification_token?: boolean
  encrypt_key?: string
  has_encrypt_key?: boolean
}

export type FeishuProjectConfig = {
  override_credentials: boolean
  domain: FeishuDomain
  app_id: string
  app_secret: string
  has_app_secret?: boolean
  redirect_uri: string
  oauth_scopes: string
  callback_mode: FeishuCallbackMode
  verification_token?: string
  has_verification_token?: boolean
  encrypt_key?: string
  has_encrypt_key?: boolean
  default_notify_enabled: boolean
  default_notify_open_ids: string[]
  default_notify_chat_ids: string[]
  default_urgent_mode: FeishuUrgentMode
  thread_aggregation_enabled: boolean
  webhook_enabled: boolean
  webhook_url: string
  webhook_secret?: string
  has_webhook_secret?: boolean
}

export type FeishuManagedServiceMeta = {
  available: boolean
  service_name: string
  status: string
  runtime_driver: 'k8s' | 'process' | 'external' | ''
  external_override_enabled: boolean
  endpoint_url: string
}

export type FeishuWorkerStatusResponse = {
  source?: 'global' | 'project'
  domain?: FeishuDomain
  app_id?: string
  callback_mode: FeishuCallbackMode
  worker: {
    connected: boolean
    status: string
    connected_at: string | null
    last_heartbeat: string | null
    last_error: string
    events_received?: number
  }
  managed_service?: FeishuManagedServiceMeta
}

export type FeishuBindingStatus = {
  bound: boolean
  configured?: boolean
  domain?: FeishuDomain
  app_id?: string
  project_id?: number
  project_name?: string
  open_id?: string
  union_id?: string
  feishu_name?: string
  feishu_avatar_url?: string
  scope?: string
  expires_at?: string | null
  has_refresh_token?: boolean
  updated_at?: string | null
}

export type FeishuAccountsResponse = {
  global: FeishuBindingStatus
  projects: FeishuBindingStatus[]
}

export type FeishuBoundUser = {
  id: number
  username: string
  first_name?: string | null
  feishu_name?: string | null
  feishu_openid?: string | null
  avatar_url?: string
  source?: 'bound' | 'email'
}

export type FeishuDirectoryUser = {
  open_id: string
  name: string
  avatar_url?: string
}

export type FeishuAvatarResponse = {
  available: boolean
  bound: boolean
  configured: boolean
  preview_url: string
  avatar_url: string
  feishu_name?: string
  open_id?: string
  reason?: string
}

export type FeishuDirectoryUsersResponse = {
  configured?: boolean
  users: FeishuDirectoryUser[]
  error?: string
  hint?: string
}

export type FeishuChatItem = {
  chat_id: string
  name: string
  description?: string
  avatar?: string
  applink_url?: string
}

export type FeishuChatsResponse = {
  configured: boolean
  chats: FeishuChatItem[]
  error?: string
  hint?: string
}

export type FeishuProjectDefaultsResponse = {
  default_notify_enabled: boolean
  default_notify_open_ids: string[]
  default_notify_chat_ids: string[]
  default_urgent_mode: FeishuUrgentMode
  thread_aggregation_enabled: boolean
  webhook_configured: boolean
  domain: FeishuDomain
  chat_applinks: Record<string, string>
}

export type FeishuTestConnectionResponse = {
  ok: boolean
  domain?: FeishuDomain
  detail?: string
  bot?: {
    app_name: string
    avatar_url: string
    open_id: string
    activate_status?: number
  }
}

export type FeishuSendTestCardResponse = {
  ok: boolean
  message?: string
  detail?: string
  message_id?: string
}

function normalizeProjectParam(projectId?: number | string | null): number | string | null {
  if (projectId === undefined || projectId === null) return null
  const text = String(projectId).trim()
  return text ? projectId : null
}

export const feishuKeys = {
  all: ['feishu-plugin'] as const,
  loginStatus: () => [...feishuKeys.all, 'login-status'] as const,
  workerStatus: (projectId?: number | string | null) =>
    [...feishuKeys.all, 'worker-status', normalizeProjectParam(projectId)] as const,
  bindingStatus: (projectId?: number | string | null) =>
    [...feishuKeys.all, 'binding-status', normalizeProjectParam(projectId)] as const,
  accounts: () => [...feishuKeys.all, 'accounts'] as const,
  boundUsers: (projectId?: number | string | null) =>
    [...feishuKeys.all, 'bound-users', normalizeProjectParam(projectId)] as const,
  directoryUsers: (projectId?: number | string | null) =>
    [...feishuKeys.all, 'directory-users', normalizeProjectParam(projectId)] as const,
  chats: (projectId?: number | string | null, keyword = '') =>
    [...feishuKeys.all, 'chats', normalizeProjectParam(projectId), keyword] as const,
  projectDefaults: (projectId: number | string | null) =>
    [...feishuKeys.all, 'project-defaults', normalizeProjectParam(projectId)] as const,
}

export const feishuApi = {
  loginStatus: () =>
    http
      .get<{ login_enabled: boolean; domain?: FeishuDomain }>('/api/feishu/login-status/')
      .then((response) => response.data),
  workerStatus: (projectId?: number | string | null) =>
    http
      .get<FeishuWorkerStatusResponse>('/api/feishu/worker-status/', {
        params: normalizeProjectParam(projectId) ? { project_id: projectId } : undefined,
      })
      .then((response) => response.data),
  loginUrl: (state?: string, projectId?: number | string | null) =>
    http
      .get<{ authorize_url: string; state?: string }>('/api/auth/feishu/login_url/', {
        params: {
          ...(state ? { state } : {}),
          ...(normalizeProjectParam(projectId) ? { project_id: projectId } : {}),
        },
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
  bindingStatus: (projectId?: number | string | null) =>
    http
      .get<FeishuBindingStatus>('/api/auth/feishu/status/', {
        params: normalizeProjectParam(projectId) ? { project_id: projectId } : undefined,
      })
      .then((response) => response.data),
  accounts: () =>
    http.get<FeishuAccountsResponse>('/api/auth/feishu/accounts/').then((response) => response.data),
  avatar: (refresh = false) =>
    http
      .get<FeishuAvatarResponse>('/api/auth/feishu/avatar/', {
        params: refresh ? { refresh: 1 } : undefined,
      })
      .then((response) => response.data),
  bind: (code: string, state?: string, projectId?: number | string | null) =>
    http
      .post<{ message: string; feishu_name: string; open_id: string; project_id?: number | null }>(
        '/api/auth/feishu/bind/',
        {
          code,
          ...(state ? { state } : {}),
          ...(normalizeProjectParam(projectId) ? { project_id: projectId } : {}),
        },
      )
      .then((response) => response.data),
  unbind: (projectId?: number | string | null) =>
    http
      .post<{ message: string }>('/api/auth/feishu/unbind/', {
        ...(normalizeProjectParam(projectId) ? { project_id: projectId } : {}),
      })
      .then((response) => response.data),
  boundUsers: (projectId?: number | string | null) =>
    http
      .get<FeishuBoundUser[] | Paginated<FeishuBoundUser>>('/api/feishu/bound-users/', {
        params: normalizeProjectParam(projectId) ? { project_id: projectId } : undefined,
      })
      .then((response) => listOf(response.data)),
  directoryUsers: (projectId?: number | string | null, refresh = false) =>
    http
      .get<FeishuDirectoryUsersResponse>('/api/feishu/users/', {
        params: {
          ...(normalizeProjectParam(projectId) ? { project_id: projectId } : {}),
          ...(refresh ? { refresh: 1 } : {}),
        },
      })
      .then((response) => response.data),
  chats: (projectId?: number | string | null, keyword = '', refresh = false) =>
    http
      .get<FeishuChatsResponse>('/api/feishu/chats/', {
        params: {
          ...(normalizeProjectParam(projectId) ? { project_id: projectId } : {}),
          ...(keyword.trim() ? { keyword: keyword.trim() } : {}),
          ...(refresh ? { refresh: 1 } : {}),
        },
      })
      .then((response) => response.data),
  projectDefaults: (projectId: number | string) =>
    http
      .get<FeishuProjectDefaultsResponse>('/api/feishu/project-defaults/', {
        params: { project_id: projectId },
      })
      .then((response) => response.data),
  testConnection: (payload: {
    project_id?: number | string | null
    domain?: FeishuDomain
    app_id?: string
    app_secret?: string
  }) =>
    http
      .post<FeishuTestConnectionResponse>('/api/feishu/test-connection/', payload)
      .then((response) => response.data),
  sendTestCard: (payload: {
    project_id?: number | string | null
    target_type: 'self' | 'open_id' | 'chat_id' | 'webhook'
    target_id?: string
    webhook_url?: string
    webhook_secret?: string
  }) =>
    http
      .post<FeishuSendTestCardResponse>('/api/feishu/send-test-card/', payload)
      .then((response) => response.data),
}

export function useFeishuBoundUsers(projectId?: number | string | null, enabled = true) {
  return useQuery({
    queryKey: feishuKeys.boundUsers(projectId),
    queryFn: () => feishuApi.boundUsers(projectId),
    enabled,
    staleTime: 60_000,
  })
}

export function useFeishuDirectoryUsers(projectId?: number | string | null, enabled = true) {
  return useQuery({
    queryKey: feishuKeys.directoryUsers(projectId),
    queryFn: () => feishuApi.directoryUsers(projectId),
    enabled,
    staleTime: 120_000,
  })
}

export function useFeishuChats(
  projectId?: number | string | null,
  keyword = '',
  enabled = true,
) {
  return useQuery({
    queryKey: feishuKeys.chats(projectId, keyword),
    queryFn: () => feishuApi.chats(projectId, keyword),
    enabled,
    staleTime: 60_000,
  })
}

export function useFeishuProjectDefaults(projectId: number | string | null, enabled = true) {
  const normalized = normalizeProjectParam(projectId)
  return useQuery({
    queryKey: feishuKeys.projectDefaults(normalized),
    queryFn: () => feishuApi.projectDefaults(normalized!),
    enabled: enabled && normalized !== null,
    staleTime: 60_000,
  })
}
