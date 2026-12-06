import { useEffect, useMemo, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { Link } from 'react-router'
import {
  Badge,
  buildPluginConfigPath,
  Button,
  formatParamValueForTextInput,
  SearchableSelect,
  TemplateInput,
  useCurrentProjectId,
  type PluginParamControlInputProps,
} from '@tasknexus/plugin-sdk'
import { feishuApi, useFeishuChats, type FeishuChatItem } from '@/service/feishu'
import { buildFeishuChatOptions, parseFeishuChatIds } from './feishu-open-id-helpers'

const TEMPLATE_PATTERN = /\$\{[^}]+\}/

function useDebouncedKeyword(keyword: string, delay = 250) {
  const [debounced, setDebounced] = useState(keyword)
  useEffect(() => {
    const timer = window.setTimeout(() => setDebounced(keyword), delay)
    return () => window.clearTimeout(timer)
  }, [keyword, delay])
  return debounced
}

function useScopedFeishuChats(projectId?: number | string | null) {
  const fallbackProjectId = useCurrentProjectId()
  const resolvedProjectId =
    projectId !== undefined && projectId !== null && String(projectId).trim() !== ''
      ? projectId
      : fallbackProjectId
  const [keyword, setKeyword] = useState('')
  const debounced = useDebouncedKeyword(keyword)
  const query = useFeishuChats(resolvedProjectId, debounced, true)
  const cacheRef = useRef<Map<string, FeishuChatItem>>(new Map())

  const liveChats = query.data?.chats ?? []
  for (const chat of liveChats) {
    cacheRef.current.set(chat.chat_id, chat)
  }

  const refresh = async () => {
    await feishuApi.chats(resolvedProjectId, debounced, true)
    await query.refetch()
  }

  return {
    projectId: resolvedProjectId,
    configured: query.data?.configured !== false,
    chats: liveChats,
    knownById: (chatId: string) => cacheRef.current.get(chatId),
    loading: query.isFetching,
    isError: query.isError || Boolean(query.data?.error),
    errorDetail: query.data?.hint || query.data?.error || '',
    setKeyword,
    refresh,
  }
}

function UnconfiguredChatNotice({ projectId }: { projectId: number | string | null }) {
  const { t } = useTranslation('feishu')
  const configPath = projectId
    ? buildPluginConfigPath('feishu', { scope: 'project', section: 'project', projectId })
    : buildPluginConfigPath('feishu', { scope: 'general', section: 'general' })
  return (
    <div className="flex flex-wrap items-center gap-1.5 text-text-tertiary system-xs-regular">
      <span>{t('paramControl.unconfiguredHint')}</span>
      <Link to={configPath} className="text-text-accent hover:underline">
        {t('paramControl.goToConfig')}
      </Link>
    </div>
  )
}

export function FeishuChatIdInput({
  value = '',
  onChange,
  placeholder,
  projectId = null,
  variables,
  disabled,
}: PluginParamControlInputProps) {
  const { t } = useTranslation('feishu')
  const chatState = useScopedFeishuChats(projectId)
  const textValue = formatParamValueForTextInput(value)
  const isTemplate = TEMPLATE_PATTERN.test(textValue)
  const currentChatId = !isTemplate ? textValue.trim() : ''

  const options = useMemo(() => {
    const mapped = buildFeishuChatOptions(chatState.chats)
    if (currentChatId && !mapped.some((item) => item.value === currentChatId)) {
      const cached = chatState.knownById(currentChatId)
      mapped.unshift({
        value: currentChatId,
        label: cached ? cached.name : currentChatId,
        description: currentChatId,
        icon: 'icon-[ri--group-line]',
      })
    }
    return mapped
  }, [chatState.chats, currentChatId, chatState])

  const selectedChat = currentChatId ? chatState.knownById(currentChatId) : undefined

  return (
    <div className="flex flex-col gap-1.5">
      {chatState.configured && (
        <div className="flex items-center gap-1.5">
          <div className="min-w-0 flex-1">
            <SearchableSelect
              value={currentChatId || null}
              options={options}
              loading={chatState.loading}
              disabled={disabled}
              clearable
              placeholder={t('paramControl.selectChat')}
              searchPlaceholder={t('paramControl.searchChat')}
              emptyText={t('paramControl.emptyChats')}
              onSearchChange={chatState.setKeyword}
              onChange={(selected: string | null) => onChange(selected ?? '')}
            />
          </div>
          {selectedChat?.applink_url && (
            <a
              href={selectedChat.applink_url}
              target="_blank"
              rel="noopener noreferrer"
              title={t('notify.openInFeishu')}
              className="inline-flex h-8 w-8 shrink-0 items-center justify-center rounded-lg border border-divider-subtle bg-components-button-secondary-bg text-text-secondary hover:bg-state-base-hover"
            >
              <span className="icon-[ri--external-link-line] size-4" />
            </a>
          )}
          <Button
            size="medium"
            variant="secondary"
            disabled={disabled || chatState.loading}
            onClick={() => void chatState.refresh()}
          >
            {t('paramControl.refresh')}
          </Button>
        </div>
      )}
      <TemplateInput
        value={textValue}
        onChange={(next: string) => onChange(next)}
        variables={variables}
        disabled={disabled}
        placeholder={placeholder ?? t('paramControl.chatPlaceholder', { template: '${...}' })}
      />
      {!chatState.configured && !chatState.loading && (
        <UnconfiguredChatNotice projectId={chatState.projectId} />
      )}
      {chatState.isError && (
        <p className="text-text-warning system-xs-regular">
          {chatState.errorDetail || t('paramControl.chatLoadFailed')}
        </p>
      )}
    </div>
  )
}

export function FeishuChatIdsInput({
  value = [],
  onChange,
  placeholder,
  projectId = null,
  variables,
  disabled,
}: PluginParamControlInputProps) {
  const { t } = useTranslation('feishu')
  const chatState = useScopedFeishuChats(projectId)
  const textValue = formatParamValueForTextInput(value)
  const isTemplate = typeof value === 'string' && TEMPLATE_PATTERN.test(value)
  const selectedIds = useMemo(() => (isTemplate ? [] : parseFeishuChatIds(value)), [value, isTemplate])

  const options = useMemo(() => {
    const mapped = buildFeishuChatOptions(chatState.chats)
    const known = new Set(mapped.map((item) => item.value))
    for (const chatId of selectedIds) {
      if (!known.has(chatId)) {
        const cached = chatState.knownById(chatId)
        mapped.unshift({
          value: chatId,
          label: cached ? cached.name : chatId,
          description: chatId,
          icon: 'icon-[ri--group-line]',
        })
        known.add(chatId)
      }
    }
    return mapped
  }, [chatState.chats, selectedIds, chatState])

  const handleManualChange = (raw: string) => {
    const trimmed = raw.trim()
    if (!trimmed) {
      onChange([])
      return
    }
    if (TEMPLATE_PATTERN.test(trimmed)) {
      onChange(raw)
      return
    }
    onChange(parseFeishuChatIds(trimmed))
  }

  return (
    <div className="flex flex-col gap-1.5">
      {chatState.configured && (
        <div className="flex items-center gap-1.5">
          <div className="min-w-0 flex-1">
            <SearchableSelect
              multiple
              value={selectedIds}
              options={options}
              loading={chatState.loading}
              disabled={disabled}
              clearable
              placeholder={t('paramControl.selectChats')}
              searchPlaceholder={t('paramControl.searchChat')}
              emptyText={t('paramControl.emptyChats')}
              onSearchChange={chatState.setKeyword}
              onChange={(next: string[]) => onChange(next)}
            />
          </div>
          <Button
            size="medium"
            variant="secondary"
            disabled={disabled || chatState.loading}
            onClick={() => void chatState.refresh()}
          >
            {t('paramControl.refresh')}
          </Button>
        </div>
      )}
      {selectedIds.length > 0 && (
        <div className="flex flex-wrap items-center gap-1.5">
          {selectedIds.map((chatId) => {
            const matched = chatState.knownById(chatId)
            const display = matched?.name || chatId
            return (
              <Badge key={chatId} className="inline-flex items-center gap-1">
                <span className="max-w-60 truncate">{display}</span>
                {matched?.applink_url && (
                  <a
                    href={matched.applink_url}
                    target="_blank"
                    rel="noopener noreferrer"
                    title={t('notify.openInFeishu')}
                    className="inline-flex items-center text-text-tertiary hover:text-text-accent"
                  >
                    <span className="icon-[ri--external-link-line] size-3" />
                  </a>
                )}
                {!disabled && (
                  <button
                    type="button"
                    aria-label={t('notify.removeChat', { name: display })}
                    className="inline-flex items-center text-text-tertiary hover:text-text-destructive"
                    onClick={() => onChange(selectedIds.filter((item) => item !== chatId))}
                  >
                    <span className="icon-[ri--close-line] size-3" />
                  </button>
                )}
              </Badge>
            )
          })}
        </div>
      )}
      <TemplateInput
        value={textValue}
        onChange={handleManualChange}
        variables={variables}
        disabled={disabled}
        placeholder={placeholder ?? t('paramControl.chatsPlaceholder', { template: '${...}' })}
      />
      {!chatState.configured && !chatState.loading && (
        <UnconfiguredChatNotice projectId={chatState.projectId} />
      )}
      {chatState.isError && (
        <p className="text-text-warning system-xs-regular">
          {chatState.errorDetail || t('paramControl.chatLoadFailed')}
        </p>
      )}
    </div>
  )
}
