import { useQuery } from '@tanstack/react-query'
import { useEffect, useMemo, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import {
  Alert,
  Button,
  Checkbox,
  cn,
  Panel,
  Popover,
  SearchInput,
  Select,
  Spinner,
  Switch,
  useProjectMembers,
  type PluginTaskNotifyPanelProps,
} from '@tasknexus/plugin-sdk'
import {
  buildFeishuOptionsFromMembers,
  mergeFeishuUserOptions,
} from '@/features/param-control/feishu-open-id-helpers'
import {
  feishuApi,
  feishuKeys,
  useFeishuBoundUsers,
  useFeishuChats,
  useFeishuDirectoryUsers,
  useFeishuProjectDefaults,
  type FeishuUrgentMode,
} from '@/service/feishu'

type FeishuUserOption = { open_id: string; name: string }

function readChannelState(value: Record<string, unknown> | undefined, isEdit: boolean) {
  const enabled = value !== undefined ? Boolean(value.enabled) : !isEdit
  const rawTargets = Array.isArray(value?.targets)
    ? value.targets.map((item) => String(item ?? '').trim()).filter(Boolean)
    : []
  const explicitChatIds = Array.isArray(value?.chat_ids)
    ? value.chat_ids.map((item) => String(item ?? '').trim()).filter(Boolean)
    : []
  const targets = rawTargets.filter((item) => !item.startsWith('oc_'))
  const chatIds = Array.from(
    new Set([...explicitChatIds, ...rawTargets.filter((item) => item.startsWith('oc_'))]),
  )
  const rawUrgent = String(value?.urgent_mode ?? 'none').trim().toLowerCase()
  const urgentMode: FeishuUrgentMode =
    rawUrgent === 'app' || rawUrgent === 'sms' || rawUrgent === 'phone' ? rawUrgent : 'none'
  const useWebhook = Boolean(value?.use_webhook)
  return { enabled, targets, chatIds, urgentMode, useWebhook }
}

export function FeishuTaskNotifyPanel({
  projectId,
  isEdit,
  value,
  onChange,
}: PluginTaskNotifyPanelProps) {
  const { t } = useTranslation('feishu')
  const [userKeyword, setUserKeyword] = useState('')
  const [chatKeyword, setChatKeyword] = useState('')
  const autoSelectedRef = useRef(false)
  const defaultsAppliedRef = useRef(false)

  const { enabled, targets, chatIds, urgentMode, useWebhook } = readChannelState(value, isEdit)
  const hasProject = projectId !== null

  const statusQuery = useQuery({
    queryKey: feishuKeys.bindingStatus(projectId),
    queryFn: () => feishuApi.bindingStatus(projectId),
    enabled: !isEdit,
  })
  const projectDefaultsQuery = useFeishuProjectDefaults(projectId, !isEdit)
  const membersQuery = useProjectMembers(enabled ? projectId : null)
  const boundUsersQuery = useFeishuBoundUsers(projectId, enabled)
  const directoryUsersQuery = useFeishuDirectoryUsers(projectId, enabled)
  const chatsQuery = useFeishuChats(projectId, '', enabled)

  const users = useMemo<FeishuUserOption[]>(() => {
    const memberOptions = buildFeishuOptionsFromMembers(membersQuery.data ?? [])
    return mergeFeishuUserOptions(
      memberOptions,
      boundUsersQuery.data ?? [],
      directoryUsersQuery.data?.users ?? [],
    ).map((item) => ({ open_id: item.value, name: item.label }))
  }, [membersQuery.data, boundUsersQuery.data, directoryUsersQuery.data])

  const chats = chatsQuery.data?.chats ?? []
  const chatMap = useMemo(() => new Map(chats.map((chat) => [chat.chat_id, chat])), [chats])

  const emitChange = (patch: {
    enabled?: boolean
    targets?: string[]
    chat_ids?: string[]
    urgent_mode?: FeishuUrgentMode
    use_webhook?: boolean
  }) => {
    const nextEnabled = patch.enabled ?? enabled
    onChange({
      enabled: nextEnabled,
      targets: nextEnabled ? (patch.targets ?? targets) : [],
      chat_ids: nextEnabled ? (patch.chat_ids ?? chatIds) : [],
      urgent_mode: nextEnabled ? (patch.urgent_mode ?? urgentMode) : 'none',
      use_webhook: nextEnabled ? (patch.use_webhook ?? useWebhook) : false,
    })
  }

  useEffect(() => {
    if (isEdit || defaultsAppliedRef.current || value !== undefined) return
    if (hasProject && projectDefaultsQuery.isLoading) return
    defaultsAppliedRef.current = true
    const defaults = projectDefaultsQuery.data
    if (defaults && (defaults.default_notify_enabled || defaults.default_notify_open_ids.length > 0 || defaults.default_notify_chat_ids.length > 0)) {
      onChange({
        enabled: true,
        targets: defaults.default_notify_open_ids,
        chat_ids: defaults.default_notify_chat_ids,
        urgent_mode: defaults.default_urgent_mode,
        use_webhook: defaults.webhook_configured,
      })
      if (defaults.default_notify_open_ids.length > 0 || defaults.default_notify_chat_ids.length > 0) {
        autoSelectedRef.current = true
      }
      return
    }
    onChange({
      enabled: true,
      targets: [],
      chat_ids: [],
      urgent_mode: defaults?.default_urgent_mode ?? 'none',
      use_webhook: Boolean(defaults?.webhook_configured),
    })
  }, [isEdit, value, hasProject, projectDefaultsQuery.isLoading, projectDefaultsQuery.data, onChange])

  useEffect(() => {
    const status = statusQuery.data
    if (
      isEdit ||
      !enabled ||
      autoSelectedRef.current ||
      targets.length > 0 ||
      chatIds.length > 0 ||
      users.length === 0 ||
      !status?.bound
    ) {
      return
    }
    const currentOpenId = String(status.open_id ?? '').trim()
    const currentName = String(status.feishu_name ?? '').trim()
    const sameName = users.filter((user) => user.name === currentName)
    const matched =
      users.find((user) => currentOpenId && user.open_id === currentOpenId)?.open_id ??
      (currentName && sameName.length === 1 ? sameName[0].open_id : '')
    if (matched) {
      autoSelectedRef.current = true
      emitChange({ enabled: true, targets: [matched] })
    }
  }, [isEdit, enabled, targets.length, chatIds.length, users, statusQuery.data])

  const userNeedle = userKeyword.trim().toLowerCase()
  const filteredUsers = userNeedle
    ? users.filter(
        (user) =>
          user.name.toLowerCase().includes(userNeedle) ||
          user.open_id.toLowerCase().includes(userNeedle),
      )
    : users

  const chatNeedle = chatKeyword.trim().toLowerCase()
  const filteredChats = chatNeedle
    ? chats.filter(
        (chat) =>
          chat.name.toLowerCase().includes(chatNeedle) ||
          chat.chat_id.toLowerCase().includes(chatNeedle),
      )
    : chats

  const userMap = useMemo(() => new Map(users.map((user) => [user.open_id, user])), [users])
  const selectedUserItems = targets.map(
    (openId) => userMap.get(openId) ?? { open_id: openId, name: openId },
  )
  const selectedChatItems = chatIds.map(
    (chatId) =>
      chatMap.get(chatId) ?? {
        chat_id: chatId,
        name: chatId,
        applink_url: projectDefaultsQuery.data?.chat_applinks?.[chatId] || '',
      },
  )

  const userSummary =
    selectedUserItems.length === 0
      ? t('notify.placeholder')
      : selectedUserItems.length <= 2
        ? selectedUserItems.map((item) => item.name).join(', ')
        : `${selectedUserItems.slice(0, 2).map((item) => item.name).join(', ')} +${selectedUserItems.length - 2}`

  const chatSummary =
    selectedChatItems.length === 0
      ? t('notify.chatPlaceholder')
      : selectedChatItems.length <= 2
        ? selectedChatItems.map((item) => item.name).join(', ')
        : `${selectedChatItems.slice(0, 2).map((item) => item.name).join(', ')} +${selectedChatItems.length - 2}`

  const toggleUser = (openId: string) =>
    emitChange({
      targets: targets.includes(openId)
        ? targets.filter((item) => item !== openId)
        : [...targets, openId],
    })

  const toggleChat = (chatId: string) =>
    emitChange({
      chat_ids: chatIds.includes(chatId)
        ? chatIds.filter((item) => item !== chatId)
        : [...chatIds, chatId],
    })

  const loadingUsers = membersQuery.isLoading || boundUsersQuery.isLoading

  return (
    <Panel className="p-5">
      <div className="flex items-center justify-between gap-3">
        <div className="flex min-w-0 items-center gap-3">
          <span className="flex size-8 shrink-0 items-center justify-center rounded-lg bg-background-section text-text-tertiary">
            <span className="icon-[ri--notification-3-line] size-4" />
          </span>
          <div className="flex min-w-0 flex-col gap-0.5">
            <span className="text-text-primary system-md-semibold">{t('notify.title')}</span>
            <span className="text-text-tertiary system-xs-regular">{t('notify.hint')}</span>
          </div>
        </div>
        <Switch
          size="lg"
          checked={enabled}
          onChange={(nextEnabled: boolean) => emitChange({ enabled: nextEnabled })}
        />
      </div>

      {enabled && (
        <div className="mt-4 flex flex-col gap-4 border-t-[0.5px] border-divider-subtle pt-4">
          <div className="flex flex-col gap-2">
            <span className="text-text-secondary system-xs-medium">{t('notify.members')}</span>
            <Popover
              onOpenChange={(open: boolean) => !open && setUserKeyword('')}
              className="flex w-(--anchor-width) min-w-72 flex-col p-1"
              trigger={
                <button
                  type="button"
                  className="flex h-8 w-full items-center gap-1 rounded-lg border border-transparent bg-components-input-bg-normal pl-3 pr-2 text-left text-components-input-text-filled outline-none system-sm-regular hover:bg-state-base-hover-alt focus-visible:ring-2 focus-visible:ring-state-accent-solid data-[popup-open]:bg-state-base-hover-alt"
                >
                  <span className="icon-[ri--team-line] size-4 shrink-0 text-text-tertiary" />
                  <span
                    className={cn(
                      'min-w-0 grow truncate',
                      selectedUserItems.length === 0 && 'text-text-placeholder',
                    )}
                  >
                    {userSummary}
                  </span>
                  <span className="icon-[ri--arrow-down-s-line] size-4 shrink-0 text-text-quaternary" />
                </button>
              }
            >
              <div className="p-1">
                <SearchInput
                  autoFocus
                  size="small"
                  value={userKeyword}
                  placeholder={t('notify.search')}
                  onChange={setUserKeyword}
                />
              </div>
              {loadingUsers ? (
                <div className="flex h-16 items-center justify-center">
                  <Spinner />
                </div>
              ) : users.length === 0 ? (
                <div className="p-1">
                  {!hasProject ? (
                    <Alert tone="warning">{t('notify.selectWorkflowFirst')}</Alert>
                  ) : (
                    <Alert tone="warning" title={t('notify.noMembers')}>
                      {t('notify.noMembersHint')}
                    </Alert>
                  )}
                </div>
              ) : (
                <>
                  <div className="flex items-center justify-between gap-2 border-b border-divider-subtle px-2 pb-1.5 pt-1 text-text-tertiary system-xs-regular">
                    <span>
                      {t('notify.summary', {
                        shown: filteredUsers.length,
                        total: users.length,
                        selected: targets.length,
                      })}
                    </span>
                    <span className="flex items-center gap-0.5">
                      <Button
                        size="small"
                        variant="ghost-accent"
                        disabled={filteredUsers.length === 0}
                        onClick={() =>
                          emitChange({
                            targets: Array.from(
                              new Set([...targets, ...filteredUsers.map((user) => user.open_id)]),
                            ),
                          })
                        }
                      >
                        {t('notify.selectFiltered')}
                      </Button>
                      <Button
                        size="small"
                        variant="ghost"
                        disabled={targets.length === 0 || filteredUsers.length === 0}
                        onClick={() => {
                          const filteredIds = new Set(filteredUsers.map((user) => user.open_id))
                          emitChange({
                            targets: targets.filter((openId) => !filteredIds.has(openId)),
                          })
                        }}
                      >
                        {t('notify.clearFiltered')}
                      </Button>
                    </span>
                  </div>
                  <div className="max-h-60 overflow-y-auto py-1">
                    {filteredUsers.length === 0 ? (
                      <div className="px-3 py-4 text-center text-text-tertiary system-xs-regular">
                        {t('notify.noMatch')}
                      </div>
                    ) : (
                      filteredUsers.map((user) => (
                        <div
                          key={user.open_id}
                          role="option"
                          aria-selected={targets.includes(user.open_id)}
                          className="flex min-h-8 cursor-pointer items-center gap-2 rounded-lg px-2 py-1.5 text-text-secondary system-sm-medium hover:bg-state-base-hover"
                          onClick={() => toggleUser(user.open_id)}
                        >
                          <span className="pointer-events-none flex">
                            <Checkbox checked={targets.includes(user.open_id)} onChange={() => undefined} />
                          </span>
                          <span className="min-w-0 grow truncate">{user.name}</span>
                        </div>
                      ))
                    )}
                  </div>
                </>
              )}
            </Popover>

            {selectedUserItems.length > 0 && (
              <div className="flex flex-wrap gap-1.5">
                {selectedUserItems.map((user) => (
                  <span
                    key={user.open_id}
                    className="inline-flex h-6 items-center gap-1 rounded-md bg-background-section pl-2 pr-1 text-text-secondary system-xs-medium"
                  >
                    <span className="max-w-40 truncate">{user.name}</span>
                    <button
                      type="button"
                      aria-label={t('notify.removeMember', { name: user.name })}
                      onClick={() =>
                        emitChange({ targets: targets.filter((item) => item !== user.open_id) })
                      }
                      className="flex size-4 items-center justify-center rounded text-text-quaternary transition-colors hover:bg-state-base-hover hover:text-text-secondary"
                    >
                      <span className="icon-[ri--close-line] size-3" />
                    </button>
                  </span>
                ))}
              </div>
            )}
          </div>

          <div className="flex flex-col gap-2">
            <span className="text-text-secondary system-xs-medium">{t('notify.chats')}</span>
            <Popover
              onOpenChange={(open: boolean) => !open && setChatKeyword('')}
              className="flex w-(--anchor-width) min-w-72 flex-col p-1"
              trigger={
                <button
                  type="button"
                  className="flex h-8 w-full items-center gap-1 rounded-lg border border-transparent bg-components-input-bg-normal pl-3 pr-2 text-left text-components-input-text-filled outline-none system-sm-regular hover:bg-state-base-hover-alt focus-visible:ring-2 focus-visible:ring-state-accent-solid data-[popup-open]:bg-state-base-hover-alt"
                >
                  <span className="icon-[ri--group-line] size-4 shrink-0 text-text-tertiary" />
                  <span
                    className={cn(
                      'min-w-0 grow truncate',
                      selectedChatItems.length === 0 && 'text-text-placeholder',
                    )}
                  >
                    {chatSummary}
                  </span>
                  <span className="icon-[ri--arrow-down-s-line] size-4 shrink-0 text-text-quaternary" />
                </button>
              }
            >
              <div className="p-1">
                <SearchInput
                  autoFocus
                  size="small"
                  value={chatKeyword}
                  placeholder={t('notify.chatSearch')}
                  onChange={setChatKeyword}
                />
              </div>
              {chatsQuery.isLoading ? (
                <div className="flex h-16 items-center justify-center">
                  <Spinner />
                </div>
              ) : chats.length === 0 ? (
                <div className="p-1">
                  <Alert tone="warning" title={t('notify.noChats')}>
                    {chatsQuery.data?.hint || chatsQuery.data?.error || t('notify.noChatsHint')}
                  </Alert>
                </div>
              ) : (
                <div className="max-h-60 overflow-y-auto py-1">
                  {filteredChats.length === 0 ? (
                    <div className="px-3 py-4 text-center text-text-tertiary system-xs-regular">
                      {t('notify.noMatch')}
                    </div>
                  ) : (
                    filteredChats.map((chat) => (
                      <div
                        key={chat.chat_id}
                        role="option"
                        aria-selected={chatIds.includes(chat.chat_id)}
                        className="flex min-h-8 cursor-pointer items-center gap-2 rounded-lg px-2 py-1.5 text-text-secondary system-sm-medium hover:bg-state-base-hover"
                        onClick={() => toggleChat(chat.chat_id)}
                      >
                        <span className="pointer-events-none flex">
                          <Checkbox checked={chatIds.includes(chat.chat_id)} onChange={() => undefined} />
                        </span>
                        <span className="min-w-0 grow truncate">{chat.name}</span>
                      </div>
                    ))
                  )}
                </div>
              )}
            </Popover>

            {selectedChatItems.length > 0 && (
              <div className="flex flex-wrap gap-1.5">
                {selectedChatItems.map((chat) => (
                  <span
                    key={chat.chat_id}
                    className="inline-flex h-6 items-center gap-1 rounded-md bg-background-section pl-2 pr-1 text-text-secondary system-xs-medium"
                  >
                    <span className="max-w-44 truncate">{chat.name}</span>
                    {chat.applink_url && (
                      <a
                        href={chat.applink_url}
                        target="_blank"
                        rel="noopener noreferrer"
                        title={t('notify.openInFeishu')}
                        className="flex size-4 items-center justify-center rounded text-text-quaternary hover:text-text-accent"
                      >
                        <span className="icon-[ri--external-link-line] size-3" />
                      </a>
                    )}
                    <button
                      type="button"
                      aria-label={t('notify.removeChat', { name: chat.name })}
                      onClick={() =>
                        emitChange({ chat_ids: chatIds.filter((item) => item !== chat.chat_id) })
                      }
                      className="flex size-4 items-center justify-center rounded text-text-quaternary transition-colors hover:bg-state-base-hover hover:text-text-secondary"
                    >
                      <span className="icon-[ri--close-line] size-3" />
                    </button>
                  </span>
                ))}
              </div>
            )}
          </div>

          <div className="grid grid-cols-1 gap-3 border-t border-divider-subtle pt-3 sm:grid-cols-2 sm:items-center">
            <div className="flex flex-col gap-1">
              <span className="text-text-secondary system-xs-medium">{t('notify.urgentMode')}</span>
              <Select
                value={urgentMode}
                options={[
                  { value: 'none', label: t('notify.urgentNone') },
                  { value: 'app', label: t('notify.urgentApp') },
                  { value: 'sms', label: t('notify.urgentSms') },
                  { value: 'phone', label: t('notify.urgentPhone') },
                ]}
                onChange={(nextMode: string) =>
                  emitChange({
                    urgent_mode:
                      nextMode === 'app' || nextMode === 'sms' || nextMode === 'phone'
                        ? nextMode
                        : 'none',
                  })
                }
              />
            </div>

            {projectDefaultsQuery.data?.webhook_configured && (
              <label className="flex cursor-pointer items-center gap-2 pt-4 text-text-secondary system-xs-medium">
                <Checkbox
                  checked={useWebhook}
                  onChange={(checked: boolean) => emitChange({ use_webhook: checked })}
                />
                <span>{t('notify.useProjectWebhook')}</span>
              </label>
            )}
          </div>
        </div>
      )}
    </Panel>
  )
}
