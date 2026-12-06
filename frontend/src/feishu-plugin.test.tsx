import {
  buildFeishuOptionsFromBoundUsers,
  buildFeishuOptionsFromMembers,
  parseFeishuOpenIds,
} from '@/features/param-control/feishu-open-id-helpers'
import feishuPlugin from '@/index'

describe('tasknexus-plugin-lark frontend plugin', () => {
  it('exports complete plugin metadata and all v2.1.0 extension points', () => {
    expect(feishuPlugin.id).toBe('feishu')
    expect(feishuPlugin.version).toBe(__TASKNEXUS_PLUGIN_VERSION__)
    expect(feishuPlugin.publicRoutes).toHaveLength(1)
    expect(feishuPlugin.publicRoutes?.[0].path).toBe('feishu-callback')
    expect(feishuPlugin.auth?.loginMode?.key).toBe('feishu-qrcode')
    expect(feishuPlugin.auth?.loginButton).toBeDefined()
    expect(feishuPlugin.settings?.general).toHaveLength(1)
    expect(feishuPlugin.personalIntegrations).toHaveLength(1)
    expect(feishuPlugin.taskCreate?.notifyChannel?.channelKey).toBe('feishu')
    expect(feishuPlugin.paramControls?.[0].type).toBe('feishu_open_id')
  })

  it('builds task notify summary only when enabled', () => {
    const getSummary = feishuPlugin.taskCreate!.notifyChannel!.getSummary!
    expect(getSummary(undefined)).toBeNull()
    expect(getSummary({ enabled: false, targets: ['ou_1'] })).toBeNull()
    expect(getSummary({ enabled: true, targets: ['ou_1', 'ou_2'] })).toBe('飞书通知 2 人')
  })

  it('parses open_id lists and extracts external_identities from project members', () => {
    expect(parseFeishuOpenIds('ou_1, ou_2')).toEqual(['ou_1', 'ou_2'])
    expect(parseFeishuOpenIds(['ou_3', ' '])).toEqual(['ou_3'])
    expect(parseFeishuOpenIds('${approver}')).toEqual([])

    expect(
      buildFeishuOptionsFromMembers([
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
      ]),
    ).toEqual([{ value: 'ou_1', label: 'Lei (李雷)' }])

    expect(
      buildFeishuOptionsFromBoundUsers([
        { id: 1, username: 'alice', first_name: 'Alice', feishu_name: 'Alice', feishu_openid: 'ou_a' },
      ]),
    ).toEqual([{ value: 'ou_a', label: 'Alice' }])
  })
})
