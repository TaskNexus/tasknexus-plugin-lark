import {
  displayUserName,
  normalizeParamDefaultValue,
  type ProjectMember,
} from '@tasknexus/plugin-sdk'
import type { FeishuBoundUser } from '@/service/feishu'

export function parseFeishuOpenIds(rawValue: unknown): string[] {
  const source = Array.isArray(rawValue)
    ? rawValue
    : normalizeParamDefaultValue(rawValue, {
        type: 'string',
        schema: { param_type: 'feishu_open_id' },
      })
  if (!Array.isArray(source)) return []
  return source.map((item) => String(item ?? '').trim()).filter(Boolean)
}

export function extractMemberFeishuIdentity(member: ProjectMember) {
  const identity = member.external_identities?.feishu
  const openId = String(identity?.external_id ?? '').trim()
  const displayName = String(identity?.display_name ?? '').trim()
  return { openId, displayName }
}

export function buildFeishuUserLabel(user: {
  username?: string | null
  first_name?: string | null
  feishu_name?: string | null
  feishu_openid?: string | null
}): string {
  const feishuName = String(user.feishu_name ?? '').trim()
  const platformName = displayUserName(user)
  if (feishuName && platformName && feishuName !== platformName) {
    return `${feishuName} (${platformName})`
  }
  return feishuName || platformName || String(user.feishu_openid ?? '').trim()
}

export function buildFeishuOptionsFromMembers(
  members: ProjectMember[],
): Array<{ value: string; label: string }> {
  const seen = new Set<string>()
  const options: Array<{ value: string; label: string }> = []
  members.forEach((member) => {
    const { openId, displayName } = extractMemberFeishuIdentity(member)
    if (!openId || seen.has(openId)) return
    seen.add(openId)
    options.push({
      value: openId,
      label: buildFeishuUserLabel({
        username: member.username,
        first_name: member.first_name,
        feishu_name: displayName,
        feishu_openid: openId,
      }),
    })
  })
  return options.sort((left, right) => left.label.localeCompare(right.label, 'zh-Hans-CN'))
}

export function buildFeishuOptionsFromBoundUsers(
  users: FeishuBoundUser[],
): Array<{ value: string; label: string }> {
  return users
    .map((user) => ({ user, openId: String(user.feishu_openid ?? '').trim() }))
    .filter(({ openId }) => Boolean(openId))
    .map(({ user, openId }) => ({ value: openId, label: buildFeishuUserLabel(user) }))
}
