import { useTranslation } from 'react-i18next'
import {
  formatParamValueForTextInput,
  SearchableSelect,
  TemplateInput,
  useProjectMembers,
  type PluginParamControlInputProps,
} from '@tasknexus/plugin-sdk'
import { useFeishuBoundUsers } from '@/service/feishu'
import {
  buildFeishuOptionsFromBoundUsers,
  buildFeishuOptionsFromMembers,
  parseFeishuOpenIds,
} from './feishu-open-id-helpers'

function hasProject(projectId: number | string | null | undefined) {
  return projectId !== null && projectId !== undefined && String(projectId).trim() !== ''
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
  const scoped = hasProject(projectId)
  const membersQuery = useProjectMembers(scoped ? projectId : null)
  const boundUsersQuery = useFeishuBoundUsers(!scoped)
  const activeQuery = scoped ? membersQuery : boundUsersQuery
  const fetchedOptions = scoped
    ? buildFeishuOptionsFromMembers(membersQuery.data ?? [])
    : buildFeishuOptionsFromBoundUsers(boundUsersQuery.data ?? [])
  const selected = parseFeishuOpenIds(value)
  const known = new Set(fetchedOptions.map((option) => option.value))
  const options = [
    ...fetchedOptions,
    ...selected.filter((item) => !known.has(item)).map((item) => ({ value: item, label: item })),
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
          loading={activeQuery.isLoading}
          disabled={disabled}
          placeholder={t('paramControl.select')}
          searchPlaceholder={t('paramControl.search')}
          emptyText={t('paramControl.empty')}
          popupWidth={288}
          className="w-48 shrink-0"
          onChange={onChange}
        />
      </div>
      {activeQuery.isError && (
        <p className="text-text-warning system-xs-regular">{t('paramControl.loadFailed')}</p>
      )}
    </div>
  )
}
