import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import { pluginsApi } from '@tasknexus/plugin-sdk'
import {
  buildFeishuChatOptions,
  buildFeishuOptionsFromBoundUsers,
  buildFeishuOptionsFromMembers,
  mergeFeishuUserOptions,
  parseFeishuChatIds,
  parseFeishuOpenIds,
} from '@/features/param-control/feishu-open-id-helpers'
import { GeneralFeishuSettingsPanel } from '@/features/settings/general-feishu-settings'
import { ProjectFeishuSettingsPanel } from '@/features/settings/project-feishu-settings'
import feishuPlugin from '@/index'
import { feishuApi } from '@/service/feishu'

describe('tasknexus-plugin-lark frontend plugin', () => {
  it('exports complete plugin metadata and all v2.5.0 extension points', () => {
    expect(feishuPlugin.id).toBe('feishu')
    expect(feishuPlugin.version).toBe(__TASKNEXUS_PLUGIN_VERSION__)
    expect(feishuPlugin.publicRoutes).toHaveLength(1)
    expect(feishuPlugin.publicRoutes?.[0].path).toBe('feishu-callback')
    expect(feishuPlugin.auth?.loginMode?.key).toBe('feishu-qrcode')
    expect(feishuPlugin.auth?.loginButton).toBeDefined()
    expect(feishuPlugin.settings?.general).toHaveLength(1)
    expect(feishuPlugin.settings?.project).toHaveLength(1)
    expect(feishuPlugin.personalIntegrations).toHaveLength(1)
    expect(feishuPlugin.taskCreate?.notifyChannel?.channelKey).toBe('feishu')
    expect(feishuPlugin.paramControls?.map((item) => item.type)).toEqual([
      'feishu_open_id',
      'feishu_user',
      'feishu_chat_id',
      'feishu_chat_ids',
    ])
    expect(feishuPlugin.thirdPartyAccounts?.[0].key).toBe('feishu')
  })

  it('builds task notify summary for users and group chats when enabled', () => {
    const getSummary = feishuPlugin.taskCreate!.notifyChannel!.getSummary!
    expect(getSummary(undefined)).toBeNull()
    expect(getSummary({ enabled: false, targets: ['ou_1'] })).toBeNull()
    expect(getSummary({ enabled: true, targets: ['ou_1', 'ou_2'] })).toBe('飞书通知 2 人')
    expect(getSummary({ enabled: true, targets: [], chat_ids: ['oc_1'] })).toBe('飞书通知 1 群')
    expect(
      getSummary({ enabled: true, targets: ['ou_1', 'oc_2'], chat_ids: ['oc_1'] }),
    ).toBe('飞书通知 1 人 · 2 群')
  })

  it('parses open_ids, chat_ids, and merges member, bound, and directory users', () => {
    expect(parseFeishuOpenIds('ou_1, ou_2')).toEqual(['ou_1', 'ou_2'])
    expect(parseFeishuOpenIds(['ou_3', ' '])).toEqual(['ou_3'])
    expect(parseFeishuOpenIds('${approver}')).toEqual([])
    expect(parseFeishuChatIds('oc_1, oc_2')).toEqual(['oc_1', 'oc_2'])
    expect(parseFeishuChatIds('["oc_3"]')).toEqual(['oc_3'])
    expect(parseFeishuChatIds('${chat}')).toEqual([])

    const memberOptions = buildFeishuOptionsFromMembers([
      {
        id: 1,
        user: 10,
        username: 'lilei',
        first_name: '李雷',
        role: 'DEVELOPER',
        external_identities: {
          feishu: { external_id: 'ou_1', display_name: 'Lei' },
        },
      },
      {
        id: 2,
        user: 11,
        username: 'hanmeimei',
        role: 'REPORTER',
        external_identities: {},
      },
    ])
    expect(memberOptions).toEqual([{ value: 'ou_1', label: 'Lei (李雷)' }])

    const boundOptions = buildFeishuOptionsFromBoundUsers([
      { id: 1, username: 'alice', first_name: 'Alice', feishu_name: 'Alice', feishu_openid: 'ou_a' },
    ])
    expect(boundOptions).toEqual([{ value: 'ou_a', label: 'Alice' }])

    const merged = mergeFeishuUserOptions(
      memberOptions,
      [{ id: 1, username: 'alice', first_name: 'Alice', feishu_name: 'Alice', feishu_openid: 'ou_a' }],
      [
        { open_id: 'ou_1', name: 'Duplicate' },
        { open_id: 'ou_dir', name: '张敏' },
      ],
    )
    expect(merged).toHaveLength(3)
    expect(new Set(merged.map((item) => item.value))).toEqual(new Set(['ou_a', 'ou_1', 'ou_dir']))
    expect(merged.find((item) => item.value === 'ou_1')?.label).toBe('Lei (李雷)')

    expect(
      buildFeishuChatOptions([{ chat_id: 'oc_1', name: '发版群', description: '通知' }]),
    ).toEqual([
      {
        value: 'oc_1',
        label: '发版群',
        description: 'oc_1 · 通知',
        icon: 'icon-[ri--group-line]',
      },
    ])
  })

  it('calls pluginsApi.getProjectConfig with (projectId, "feishu") order and skips workerStatus when override is off', async () => {
    const getProjectConfigMock = vi.mocked(pluginsApi.getProjectConfig)
    getProjectConfigMock.mockResolvedValue({
      project_id: 42,
      plugin_id: 'feishu',
      config: {
        override_credentials: false,
        domain: 'feishu',
        default_notify_enabled: false,
        default_notify_open_ids: [],
        default_notify_chat_ids: [],
        default_urgent_mode: 'none',
        thread_aggregation_enabled: true,
        webhook_enabled: false,
        webhook_url: '',
      },
      updated_at: null,
    })
    const workerStatusSpy = vi.spyOn(feishuApi, 'workerStatus').mockResolvedValue({
      callback_mode: 'long_connection',
      worker: {
        connected: true,
        status: 'connected',
        connected_at: null,
        last_heartbeat: null,
        last_error: '',
      },
    })
    vi.spyOn(feishuApi, 'boundUsers').mockResolvedValue([])
    vi.spyOn(feishuApi, 'directoryUsers').mockResolvedValue({ configured: true, users: [] })
    vi.spyOn(feishuApi, 'chats').mockResolvedValue({ configured: true, chats: [] })

    const queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    })
    render(
      <QueryClientProvider client={queryClient}>
        <ProjectFeishuSettingsPanel projectId="42" onDirtyChange={vi.fn()} />
      </QueryClientProvider>,
    )

    await waitFor(() => {
      expect(getProjectConfigMock).toHaveBeenCalledWith('42', 'feishu')
    })
    expect(workerStatusSpy).not.toHaveBeenCalled()
  })

  it('renders GeneralFeishuSettingsPanel capability badge and switches callback mode', async () => {
    vi.mocked(pluginsApi.getGlobalConfig).mockResolvedValue({
      plugin_id: 'feishu',
      config: {
        domain: 'feishu',
        app_id: 'cli_123',
        app_secret: 'sec***',
        has_app_secret: true,
        redirect_uri: 'https://tn.example.com/feishu-callback',
        oauth_scopes: 'contact:user.base:readonly offline_access',
        site_url: 'https://tn.example.com',
        login_enabled: true,
        callback_mode: 'long_connection',
        auto_match_email: true,
        url_preview_enabled: false,
        chatops_enabled: true,
        verification_token: 'vt***',
        has_verification_token: true,
        encrypt_key: 'ek***',
        has_encrypt_key: true,
      },
      updated_at: null,
    })
    vi.spyOn(feishuApi, 'workerStatus').mockResolvedValue({
      callback_mode: 'long_connection',
      worker: {
        connected: true,
        status: 'connected',
        connected_at: null,
        last_heartbeat: '2026-01-01T00:00:00Z',
        last_error: '',
      },
      managed_service: {
        available: true,
        service_name: 'gateway',
        status: 'READY',
        runtime_driver: 'k8s',
        external_override_enabled: false,
        endpoint_url: 'http://tn-psvc-feishu-gateway:8790',
      },
    })

    const queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    })
    render(
      <QueryClientProvider client={queryClient}>
        <GeneralFeishuSettingsPanel onDirtyChange={vi.fn()} />
      </QueryClientProvider>,
    )

    expect(await screen.findByText('3 / 4')).toBeTruthy()
    expect(await screen.findByText('gatewayDriverK8s')).toBeTruthy()
    fireEvent.click(screen.getByRole('radio', { name: 'modeHttpShort' }))
    expect(screen.getByDisplayValue('https://tn.example.com/api/feishu/card-callback/')).toBeTruthy()
    expect(screen.getByText('已配置 · vt***')).toBeTruthy()
    expect(screen.getByText('已配置 · ek***')).toBeTruthy()
  })

  it('enables workerStatus and renders masked HTTP secrets when override_credentials is enabled', async () => {
    vi.mocked(pluginsApi.getProjectConfig).mockResolvedValue({
      project_id: 42,
      plugin_id: 'feishu',
      config: {
        override_credentials: true,
        domain: 'feishu',
        app_id: 'cli_proj',
        app_secret: 'psec***',
        has_app_secret: true,
        callback_mode: 'long_connection',
        verification_token: 'pvt***',
        has_verification_token: true,
        encrypt_key: 'pek***',
        has_encrypt_key: true,
        default_notify_enabled: false,
        default_notify_open_ids: [],
        default_notify_chat_ids: [],
        default_urgent_mode: 'none',
        thread_aggregation_enabled: true,
        webhook_enabled: false,
        webhook_url: '',
      },
      updated_at: null,
    })
    const workerStatusSpy = vi.spyOn(feishuApi, 'workerStatus').mockResolvedValue({
      callback_mode: 'long_connection',
      worker: {
        connected: true,
        status: 'connected',
        connected_at: null,
        last_heartbeat: null,
        last_error: '',
      },
    })
    vi.spyOn(feishuApi, 'boundUsers').mockResolvedValue([])
    vi.spyOn(feishuApi, 'directoryUsers').mockResolvedValue({ configured: true, users: [] })
    vi.spyOn(feishuApi, 'chats').mockResolvedValue({ configured: true, chats: [] })

    const queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    })
    render(
      <QueryClientProvider client={queryClient}>
        <ProjectFeishuSettingsPanel projectId="42" onDirtyChange={vi.fn()} />
      </QueryClientProvider>,
    )

    await waitFor(() => {
      expect(workerStatusSpy).toHaveBeenCalledWith('42')
    })
    fireEvent.click(screen.getByRole('radio', { name: 'modeHttpShort' }))
    expect(screen.getByText('已配置 · pvt***')).toBeTruthy()
    expect(screen.getByText('已配置 · pek***')).toBeTruthy()
  })
})
