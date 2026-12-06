import {
  displayUserName,
  normalizeParamDefaultValue,
  type ProjectMember,
} from '@tasknexus/plugin-sdk'
import type { FeishuBoundUser, FeishuChatItem, FeishuDirectoryUser } from '@/service/feishu'

const TEMPLATE_PATTERN = /\$\{[^}]+\}/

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

export function parseFeishuChatIds(rawValue: unknown): string[] {
  if (Array.isArray(rawValue)) {
    return rawValue.map((item) => String(item ?? '').trim()).filter(Boolean)
  }
  if (typeof rawValue === 'string') {
    const trimmed = rawValue.trim()
    if (!trimmed || TEMPLATE_PATTERN.test(trimmed)) return []
    try {
      const parsed = JSON.parse(trimmed)
      if (Array.isArray(parsed)) {
        return parsed.map((item) => String(item ?? '').trim()).filter(Boolean)
      }
    } catch {
      return trimmed
        .split(/[\n,]/)
        .map((item) => item.trim())
        .filter(Boolean)
    }
  }
  return []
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

export function mergeFeishuUserOptions(
  primaryOptions: Array<{ value: string; label: string }>,
  boundUsers: FeishuBoundUser[] = [],
  directoryUsers: FeishuDirectoryUser[] = [],
): Array<{ value: string; label: string }> {
  const seen = new Set<string>()
  const merged: Array<{ value: string; label: string }> = []

  const append = (value: string, label: string) => {
    const cleaned = value.trim()
    if (!cleaned || seen.has(cleaned)) return
    seen.add(cleaned)
    merged.push({ value: cleaned, label: label.trim() || cleaned })
  }

  primaryOptions.forEach((option) => append(option.value, option.label))
  buildFeishuOptionsFromBoundUsers(boundUsers).forEach((option) => append(option.value, option.label))
  directoryUsers.forEach((user) => append(user.open_id, user.name || user.open_id))

  return merged.sort((left, right) => left.label.localeCompare(right.label, 'zh-Hans-CN'))
}

export function buildFeishuChatOptions(
  chats: FeishuChatItem[],
): Array<{ value: string; label: string; description?: string; icon?: string }> {
  return chats.map((chat) => ({
    value: chat.chat_id,
    label: chat.name || chat.chat_id,
    description: chat.description ? `${chat.chat_id} · ${chat.description}` : chat.chat_id,
    icon: 'icon-[ri--group-line]',
  }))
}
