import { useQuery } from '@tanstack/react-query'
import { useEffect, useMemo, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import {
  Alert,
  Button,
  Checkbox,
  cn,
  displayUserName,
  Panel,
  Popover,
  SearchInput,
  Spinner,
  Switch,
  useProjectMembers,
  type PluginTaskNotifyPanelProps,
  type ProjectMember,
} from '@tasknexus/plugin-sdk'
import { extractMemberFeishuIdentity } from '@/features/param-control/feishu-open-id-helpers'
import { feishuApi, feishuKeys } from '@/service/feishu'

type FeishuUser = { open_id: string; name: string }

function normalizeFeishuUsers(members: ProjectMember[]): FeishuUser[] {
  const seen = new Set<string>()
  const users: FeishuUser[] = []
  members.forEach((member) => {
    const { openId, displayName } = extractMemberFeishuIdentity(member)
    if (!openId || seen.has(openId)) return
    seen.add(openId)
    const name = String(displayName || displayUserName(member) || openId).trim() || openId
    users.push({ open_id: openId, name })
  })
  return users.sort((left, right) => left.name.localeCompare(right.name, 'zh-Hans-CN'))
}

function readChannelState(value: Record<string, unknown> | undefined, isEdit: boolean) {
  const enabled = value !== undefined ? Boolean(value.enabled) : !isEdit
  const targets = Array.isArray(value?.targets)
    ? value.targets.map((item) => String(item ?? '').trim()).filter(Boolean)
    : []
  return { enabled, targets }
}

export function FeishuTaskNotifyPanel({
  projectId,
  isEdit,
  value,
  onChange,
}: PluginTaskNotifyPanelProps) {
  const { t } = useTranslation('feishu')
  const [keyword, setKeyword] = useState('')
  const autoSelectedRef = useRef(false)
  const initializedRef = useRef(false)

  const { enabled, targets } = readChannelState(value, isEdit)
  const hasProject = projectId !== null

  const statusQuery = useQuery({
    queryKey: feishuKeys.bindingStatus(),
    queryFn: feishuApi.bindingStatus,
    enabled: !isEdit,
  })
  const membersQuery = useProjectMembers(enabled ? projectId : null)
  const users = useMemo(() => normalizeFeishuUsers(membersQuery.data ?? []), [membersQuery.data])
  const selected = membersQuery.data
    ? targets.filter((openId) => users.some((user) => user.open_id === openId))
    : targets

  useEffect(() => {
    if (initializedRef.current || value !== undefined || isEdit) return
    initializedRef.current = true
    onChange({ enabled: true, targets: [] })
  }, [value, isEdit, onChange])

  useEffect(() => {
    const status = statusQuery.data
    if (
      isEdit ||
      !enabled ||
      autoSelectedRef.current ||
      selected.length > 0 ||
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
      onChange({ enabled: true, targets: [matched] })
    }
  }, [isEdit, enabled, selected.length, users, statusQuery.data, onChange])

  const setEnabled = (nextEnabled: boolean) => {
    onChange({ enabled: nextEnabled, targets: nextEnabled ? selected : [] })
  }

  const setSelected = (nextTargets: string[]) => {
    onChange({ enabled, targets: nextTargets })
  }

  const needle = keyword.trim().toLowerCase()
  const filtered = needle
    ? users.filter(
        (user) =>
          user.name.toLowerCase().includes(needle) || user.open_id.toLowerCase().includes(needle),
      )
    : users
  const selectedUsers = users.filter((user) => selected.includes(user.open_id))
  const selectedNames = selectedUsers.map((user) => user.name)
  const summary =
    selectedNames.length === 0
      ? t('notify.placeholder')
      : selectedNames.length <= 2
        ? selectedNames.join(', ')
        : `${selectedNames.slice(0, 2).join(', ')} +${selectedNames.length - 2}`

  const toggle = (openId: string) =>
    setSelected(
      selected.includes(openId)
        ? selected.filter((item) => item !== openId)
        : [...selected, openId],
    )

  const emptyContent = !hasProject ? (
    <Alert tone="warning">{t('notify.selectWorkflowFirst')}</Alert>
  ) : membersQuery.isError ? (
    <Alert tone="error">{t('notify.requestFailed')}</Alert>
  ) : (
    <Alert tone="warning" title={t('notify.noMembers')}>
      {t('notify.noMembersHint')}
    </Alert>
  )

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
        <Switch size="lg" checked={enabled} onChange={setEnabled} />
      </div>

      {enabled && (
        <div className="mt-4 flex flex-col gap-2.5 border-t-[0.5px] border-divider-subtle pt-4">
          <span className="text-text-secondary system-xs-medium">{t('notify.members')}</span>
          <Popover
            onOpenChange={(open: boolean) => !open && setKeyword('')}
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
                    selectedNames.length === 0 && 'text-text-placeholder',
                  )}
                >
                  {summary}
                </span>
                <span className="icon-[ri--arrow-down-s-line] size-4 shrink-0 text-text-quaternary" />
              </button>
            }
          >
            <div className="p-1">
              <SearchInput
                autoFocus
                size="small"
                value={keyword}
                placeholder={t('notify.search')}
                onChange={setKeyword}
              />
            </div>
            {membersQuery.isLoading ? (
              <div className="flex h-16 items-center justify-center">
                <Spinner />
              </div>
            ) : users.length === 0 ? (
              <div className="p-1">{emptyContent}</div>
            ) : (
              <>
                <div className="flex items-center justify-between gap-2 border-b border-divider-subtle px-2 pb-1.5 pt-1 text-text-tertiary system-xs-regular">
                  <span>
                    {t('notify.summary', {
                      shown: filtered.length,
                      total: users.length,
                      selected: selected.length,
                    })}
                  </span>
                  <span className="flex items-center gap-0.5">
                    <Button
                      size="small"
                      variant="ghost-accent"
                      disabled={filtered.length === 0}
                      onClick={() =>
                        setSelected(
                          Array.from(new Set([...selected, ...filtered.map((user) => user.open_id)])),
                        )
                      }
                    >
                      {t('notify.selectFiltered')}
                    </Button>
                    <Button
                      size="small"
                      variant="ghost"
                      disabled={selected.length === 0 || filtered.length === 0}
                      onClick={() => {
                        const filteredIds = new Set(filtered.map((user) => user.open_id))
                        setSelected(selected.filter((openId) => !filteredIds.has(openId)))
                      }}
                    >
                      {t('notify.clearFiltered')}
                    </Button>
                  </span>
                </div>
                <div className="max-h-72 overflow-y-auto py-1">
                  {filtered.length === 0 ? (
                    <div className="px-3 py-4 text-center text-text-tertiary system-xs-regular">
                      {t('notify.noMatch')}
                    </div>
                  ) : (
                    filtered.map((user) => (
                      <div
                        key={user.open_id}
                        role="option"
                        aria-selected={selected.includes(user.open_id)}
                        className="flex min-h-8 cursor-pointer items-center gap-2 rounded-lg px-2 py-1.5 text-text-secondary system-sm-medium hover:bg-state-base-hover"
                        onClick={() => toggle(user.open_id)}
                      >
                        <span className="pointer-events-none flex">
                          <Checkbox checked={selected.includes(user.open_id)} onChange={() => undefined} />
                        </span>
                        <span className="min-w-0 grow truncate">{user.name}</span>
                      </div>
                    ))
                  )}
                </div>
              </>
            )}
          </Popover>

          {selectedUsers.length > 0 && (
            <div className="flex flex-wrap gap-1.5">
              {selectedUsers.map((user) => (
                <span
                  key={user.open_id}
                  className="inline-flex h-6 items-center gap-1 rounded-md bg-background-section pl-2 pr-1 text-text-secondary system-xs-medium"
                >
                  <span className="max-w-40 truncate">{user.name}</span>
                  <button
                    type="button"
                    aria-label={t('notify.removeMember', { name: user.name })}
                    onClick={() => setSelected(selected.filter((item) => item !== user.open_id))}
                    className="flex size-4 items-center justify-center rounded text-text-quaternary transition-colors hover:bg-state-base-hover hover:text-text-secondary"
                  >
                    <span className="icon-[ri--close-line] size-3" />
                  </button>
                </span>
              ))}
            </div>
          )}
        </div>
      )}
    </Panel>
  )
}
