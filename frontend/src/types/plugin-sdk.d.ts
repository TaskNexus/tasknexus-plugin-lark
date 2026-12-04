declare module '@tasknexus/plugin-sdk' {
  import type { AxiosInstance } from 'axios'
  import type { ComponentType, ReactNode } from 'react'
  import type { RouteObject } from 'react-router'

  export type ParamValueType = 'string' | 'int' | 'float' | 'bool' | 'dict'

  export type WebhookVariableOption = {
    path: string
    label: string
    description?: string
  }

  export type TokenPair = { access: string; refresh: string }

  export type ExternalIdentitySummary = {
    external_id?: string
    union_id?: string
    display_name?: string
    avatar_url?: string
  }

  export type ProjectMember = {
    id: number
    user: number
    username: string
    first_name?: string | null
    role: string
    external_identities?: Record<string, ExternalIdentitySummary>
    [key: string]: unknown
  }

  export type PluginLocaleResources = {
    zh: Record<string, Record<string, unknown>>
    en: Record<string, Record<string, unknown>>
  }

  export type PluginGeneralSettingsSectionProps = {
    onDirtyChange: (dirty: boolean) => void
  }

  export type PluginGeneralSettingsSection = {
    key: string
    labelKey: string
    titleKey: string
    descriptionKey: string
    namespace?: string
    icon: string
    wide?: boolean
    component: ComponentType<PluginGeneralSettingsSectionProps>
  }

  export type PluginSettingsExtension = {
    general?: PluginGeneralSettingsSection[]
  }

  export type PluginLoginActionProps = {
    onSuccess: () => void
  }

  export type PluginAuthExtension = {
    useStatus: () => { enabled: boolean; loading?: boolean }
    loginMode?: {
      key: string
      labelKey: string
      namespace?: string
      icon: string
      component: ComponentType<PluginLoginActionProps>
    }
    loginButton?: ComponentType<PluginLoginActionProps>
  }

  export type PluginPersonalIntegrationItem = {
    key: string
    component: ComponentType
  }

  export type PluginTaskNotifyPanelProps = {
    projectId: number | null
    isEdit: boolean
    value: Record<string, unknown> | undefined
    onChange: (next: Record<string, unknown> | undefined) => void
  }

  export type PluginTaskCreateNotifyChannel = {
    channelKey: string
    labelKey: string
    namespace?: string
    icon: string
    getSummary?: (value: Record<string, unknown> | undefined) => string | null
    component: ComponentType<PluginTaskNotifyPanelProps>
  }

  export type PluginTaskCreateExtension = {
    notifyChannel?: PluginTaskCreateNotifyChannel
  }

  export type PluginParamControlInputProps = {
    value: unknown
    onChange: (value: unknown) => void
    placeholder?: string
    projectId?: number | string | null
    variables?: WebhookVariableOption[]
    disabled?: boolean
  }

  export type PluginParamControlDefinition = {
    type: string
    labelKey: string
    namespace?: string
    supportedValueTypes: ParamValueType[]
    multiValue?: boolean
    inputComponent: ComponentType<PluginParamControlInputProps>
  }

  export type TaskNexusFrontendPlugin = {
    id: string
    version: string
    routes?: RouteObject[]
    publicRoutes?: RouteObject[]
    settings?: PluginSettingsExtension
    auth?: PluginAuthExtension
    personalIntegrations?: PluginPersonalIntegrationItem[]
    taskCreate?: PluginTaskCreateExtension
    paramControls?: PluginParamControlDefinition[]
    locales?: PluginLocaleResources
  }

  export type PluginGlobalConfigResponse<T = Record<string, unknown>> = {
    plugin_id: string
    config: T
    updated_at: string | null
  }

  export function definePlugin(plugin: TaskNexusFrontendPlugin): TaskNexusFrontendPlugin
  export const http: AxiosInstance
  export function errorMessage(error: unknown, fallback?: string): string
  export function listOf<T>(data: T[] | { results?: T[] }): T[]
  export const pluginKeys: {
    globalConfig: (pluginId: string) => readonly unknown[]
  }
  export const pluginsApi: {
    getGlobalConfig: <T = Record<string, unknown>>(
      pluginId: string,
    ) => Promise<PluginGlobalConfigResponse<T>>
    updateGlobalConfig: <T = Record<string, unknown>>(
      pluginId: string,
      config: T,
    ) => Promise<PluginGlobalConfigResponse<T>>
  }
  export const useAuthStore: {
    getState: () => {
      authenticated: boolean
      establishSession: (tokens: TokenPair) => Promise<void>
    }
  }
  export function useProjectMembers(projectId: number | string | null | undefined): {
    data?: ProjectMember[]
    isLoading: boolean
    isError: boolean
  }
  export function displayUserName(user: {
    username?: string | null
    first_name?: string | null
    [key: string]: unknown
  }): string
  export function formatParamValueForTextInput(value: unknown): string
  export function normalizeParamDefaultValue(
    rawValue: unknown,
    spec: { type: ParamValueType; schema?: Record<string, unknown> },
  ): unknown
  export function formatDateTime(value?: string | null): string

  export const Alert: ComponentType<any>
  export const Avatar: ComponentType<any>
  export const Badge: ComponentType<any>
  export const Button: ComponentType<any>
  export const Checkbox: ComponentType<any>
  export const Field: ComponentType<any>
  export const FieldGroup: ComponentType<any>
  export const Input: ComponentType<any>
  export const Loading: ComponentType<any>
  export const Panel: ComponentType<any>
  export const Popover: ComponentType<any>
  export const SearchInput: ComponentType<any>
  export const SearchableSelect: ComponentType<any>
  export const Select: ComponentType<any>
  export const Spinner: ComponentType<any>
  export const Switch: ComponentType<any>
  export const TemplateInput: ComponentType<any>
  export const AuthStatus: ComponentType<{
    tone: 'loading' | 'error' | 'success'
    title: string
    description?: string
    action?: { label: string; to: string }
  }>
  export function cn(...inputs: Array<string | false | null | undefined>): string
  export function confirm(options: {
    title: string
    description?: string
    confirmText?: string
  }): Promise<boolean>
  export const toast: {
    success: (title: string, description?: string) => void
    error: (title: string, description?: string) => void
  }
}
