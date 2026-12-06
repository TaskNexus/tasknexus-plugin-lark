import React from 'react'

export function definePlugin<T>(plugin: T): T {
  return plugin
}

export const http = {
  get: vi.fn(),
  post: vi.fn(),
  patch: vi.fn(),
  put: vi.fn(),
  delete: vi.fn(),
}

export function errorMessage(error: unknown, fallback = '操作失败'): string {
  if (error instanceof Error && error.message) return error.message
  return fallback
}

export function listOf<T>(data: T[] | { results?: T[] }): T[] {
  return Array.isArray(data) ? data : (data.results ?? [])
}

export function buildPluginConfigPath(pluginId: string, options?: Record<string, unknown>) {
  return `/plugins/${pluginId}/config${options?.projectId ? `?project=${options.projectId}` : ''}`
}

export function useCurrentProjectId() {
  return null
}

export const pluginKeys = {
  globalConfig: (pluginId: string) => ['platform-plugins', 'global-config', pluginId] as const,
  projectConfig: (projectId: number | string, pluginId: string) =>
    ['platform-plugins', 'project-config', String(projectId), pluginId] as const,
}

export const pluginsApi = {
  getGlobalConfig: vi.fn(),
  updateGlobalConfig: vi.fn(),
  getProjectConfig: vi.fn(),
  updateProjectConfig: vi.fn(),
}

export const useAuthStore = {
  getState: () => ({
    authenticated: true,
    establishSession: vi.fn().mockResolvedValue(undefined),
  }),
}

export function useProjectMembers() {
  return { data: [], isLoading: false, isError: false }
}

export function displayUserName(user: { username?: string | null; first_name?: string | null }) {
  return String(user.first_name || user.username || '')
}

export function formatParamValueForTextInput(value: unknown): string {
  if (Array.isArray(value)) return value.join(', ')
  if (value === null || value === undefined) return ''
  return String(value)
}

export function normalizeParamDefaultValue(rawValue: unknown): unknown {
  if (Array.isArray(rawValue)) return rawValue
  const text = String(rawValue ?? '').trim()
  if (!text) return []
  if (text.includes('${')) return text
  return text.split(',').map((item) => item.trim()).filter(Boolean)
}

export function formatDateTime(value?: string | null): string {
  return value || '-'
}

export function cn(...inputs: Array<string | false | null | undefined>) {
  return inputs.filter(Boolean).join(' ')
}

export const confirm = vi.fn().mockResolvedValue(true)
export const toast = { success: vi.fn(), error: vi.fn() }

export const Alert = ({ title, children }: any) => React.createElement('div', null, title, children)
export const Avatar = ({ name }: any) => React.createElement('span', null, name)
export const Badge = ({ children }: any) => React.createElement('span', null, children)
export const Button = ({ children, onClick, disabled, type = 'button' }: any) =>
  React.createElement('button', { type, onClick, disabled }, children)
export const Checkbox = ({ checked, onChange }: any) =>
  React.createElement('input', {
    type: 'checkbox',
    checked: Boolean(checked),
    onChange: (event: any) => onChange?.(event.target.checked),
  })
export const Field = ({ label, hint, children }: any) =>
  React.createElement('label', null, label, children, hint)
export const FieldGroup = ({ title, description, children }: any) =>
  React.createElement('section', null, title, description, children)
export const Input = (props: any) => React.createElement('input', props)
export const Loading = () => React.createElement('div', null, 'Loading')
export const Panel = ({ children, className }: any) =>
  React.createElement('div', { className }, children)
export const Popover = ({ trigger, children }: any) =>
  React.createElement('div', null, trigger, children)
export const SearchInput = ({ value, onChange, placeholder }: any) =>
  React.createElement('input', {
    value,
    placeholder,
    onChange: (event: any) => onChange?.(event.target.value),
  })
export const SearchableSelect = ({ options = [], value = [], onChange }: any) =>
  React.createElement(
    'select',
    {
      multiple: true,
      value,
      onChange: (event: any) =>
        onChange?.(Array.from(event.target.selectedOptions).map((item: any) => item.value)),
    },
    options.map((option: any) =>
      React.createElement('option', { key: option.value, value: option.value }, option.label),
    ),
  )
export const Select = ({ options = [], value, onChange }: any) =>
  React.createElement(
    'select',
    { value, onChange: (event: any) => onChange?.(event.target.value) },
    options.map((option: any) =>
      React.createElement('option', { key: option.value, value: option.value }, option.label),
    ),
  )
export const Spinner = () => React.createElement('span', null, '...')
export const Switch = ({ checked, onChange }: any) =>
  React.createElement('input', {
    type: 'checkbox',
    role: 'switch',
    checked: Boolean(checked),
    onChange: (event: any) => onChange?.(event.target.checked),
  })
export const TemplateInput = ({ value, onChange, placeholder, disabled }: any) =>
  React.createElement('input', {
    value,
    placeholder,
    disabled,
    onChange: (event: any) => onChange?.(event.target.value),
  })
export const AuthStatus = ({ title, description }: any) =>
  React.createElement('div', null, title, description)
