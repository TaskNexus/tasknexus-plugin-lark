import { useMemo, type ReactNode } from 'react'
import { useTranslation } from 'react-i18next'
import {
  Avatar,
  Button,
  formatParamValueForTextInput,
  SearchableSelect,
  TemplateInput,
  useCurrentProjectId,
  useProjectMembers,
  type PluginParamControlInputProps,
} from '@tasknexus/plugin-sdk'
import { useFeishuBoundUsers, useFeishuDirectoryUsers } from '@/service/feishu'
import {
  buildFeishuOptionsFromMembers,
  mergeFeishuUserOptions,
  parseFeishuOpenIds,
} from './feishu-open-id-helpers'

const TEMPLATE_PATTERN = /\$\{[^}]+\}/

function resolveProjectId(
  explicitProjectId: number | string | null | undefined,
  fallbackProjectId: number | string | null | undefined,
) {
  if (
    explicitProjectId !== undefined &&
    explicitProjectId !== null &&
    String(explicitProjectId).trim() !== ''
  ) {
    return explicitProjectId
  }
  if (
    fallbackProjectId !== undefined &&
    fallbackProjectId !== null &&
    String(fallbackProjectId).trim() !== ''
  ) {
    return fallbackProjectId
  }
  return null
}

function useMergedFeishuUsers(projectId?: number | string | null) {
  const fallbackProjectId = useCurrentProjectId()
  const resolvedProjectId = resolveProjectId(projectId, fallbackProjectId)
  const scoped = resolvedProjectId !== null
  const membersQuery = useProjectMembers(scoped ? resolvedProjectId : null)
  const boundUsersQuery = useFeishuBoundUsers(resolvedProjectId, true)
  const directoryUsersQuery = useFeishuDirectoryUsers(resolvedProjectId, true)

  const options = useMemo(() => {
    const memberOptions = scoped ? buildFeishuOptionsFromMembers(membersQuery.data ?? []) : []
    return mergeFeishuUserOptions(
      memberOptions,
      boundUsersQuery.data ?? [],
      directoryUsersQuery.data?.users ?? [],
    )
  }, [scoped, membersQuery.data, boundUsersQuery.data, directoryUsersQuery.data])

  const loading =
    (scoped && membersQuery.isLoading) ||
    boundUsersQuery.isLoading ||
    directoryUsersQuery.isFetching
  const isError =
    (scoped && membersQuery.isError && boundUsersQuery.isError) ||
    (!scoped && boundUsersQuery.isError && directoryUsersQuery.isError)

  const refresh = () => {
    void boundUsersQuery.refetch()
    void directoryUsersQuery.refetch()
  }

  return { options, loading, isError, refresh }
}

export function FeishuOpenIdInput({
  value = [],
  onChange,
  placeholder,
  projectId = null,
  variables,
  disabled,
}: PluginParamControlInputProps) {
  const { t } = useTranslation('feishu')
  const state = useMergedFeishuUsers(projectId)
  const selected = parseFeishuOpenIds(value)
  const known = new Set(state.options.map((option) => option.value))
  const options = [
    ...state.options.map((option) => ({
      value: option.value,
      label: option.label,
      icon: (
        <Avatar
          name={option.label}
          src={option.avatarUrl}
          size={20}
          className="rounded-full"
        />
      ),
    })),
    ...selected
      .filter((item) => !known.has(item))
      .map((item) => ({ value: item, label: item })),
  ]

  return (
    <div className="flex flex-col gap-1">
      <div className="flex items-center gap-2">
        <TemplateInput
          value={formatParamValueForTextInput(value)}
          onChange={onChange}
          variables={variables}
          placeholder={placeholder ?? t('paramControl.placeholder', { template: '${...}' })}
          disabled={disabled}
          className="min-w-0 flex-1"
        />
        <SearchableSelect
          multiple
          value={selected}
          options={options}
          loading={state.loading}
          disabled={disabled}
          placeholder={t('paramControl.select')}
          searchPlaceholder={t('paramControl.search')}
          emptyText={t('paramControl.empty')}
          popupWidth={300}
          className="w-48 shrink-0"
          onChange={onChange}
        />
        <Button
          size="medium"
          variant="secondary"
          disabled={disabled || state.loading}
          onClick={state.refresh}
        >
          {t('paramControl.refresh')}
        </Button>
      </div>
      {state.isError && (
        <p className="text-text-warning system-xs-regular">{t('paramControl.loadFailed')}</p>
      )}
    </div>
  )
}

export function FeishuUserSelectInput({
  value = '',
  onChange,
  placeholder,
  projectId = null,
  variables,
  disabled,
}: PluginParamControlInputProps) {
  const { t } = useTranslation('feishu')
  const state = useMergedFeishuUsers(projectId)
  const textValue = formatParamValueForTextInput(value)
  const isTemplate = TEMPLATE_PATTERN.test(textValue)
  const currentOpenId = !isTemplate ? textValue.trim() : ''
  const options = useMemo(() => {
    const list: Array<{ value: string; label: string; icon?: ReactNode }> =
      state.options.map((option) => ({
        value: option.value,
        label: option.label,
        icon: (
          <Avatar
            name={option.label}
            src={option.avatarUrl}
            size={20}
            className="rounded-full"
          />
        ),
      }))
    if (currentOpenId && !list.some((option) => option.value === currentOpenId)) {
      list.unshift({ value: currentOpenId, label: currentOpenId })
    }
    return list
  }, [state.options, currentOpenId])

  return (
    <div className="flex flex-col gap-1">
      <div className="flex items-center gap-2">
        <TemplateInput
          value={textValue}
          onChange={(next: string) => onChange(next)}
          variables={variables}
          placeholder={placeholder ?? t('paramControl.userPlaceholder', { template: '${...}' })}
          disabled={disabled}
          className="min-w-0 flex-1"
        />
        <SearchableSelect
          value={currentOpenId || null}
          options={options}
          loading={state.loading}
          disabled={disabled}
          clearable
          placeholder={t('paramControl.selectSingleUser')}
          searchPlaceholder={t('paramControl.search')}
          emptyText={t('paramControl.empty')}
          popupWidth={300}
          className="w-48 shrink-0"
          onChange={(selected: string | null) => onChange(selected ?? '')}
        />
        <Button
          size="medium"
          variant="secondary"
          disabled={disabled || state.loading}
          onClick={state.refresh}
        >
          {t('paramControl.refresh')}
        </Button>
      </div>
      {state.isError && (
        <p className="text-text-warning system-xs-regular">{t('paramControl.loadFailed')}</p>
      )}
    </div>
  )
}
