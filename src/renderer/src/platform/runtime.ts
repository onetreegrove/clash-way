import { invokeCommand } from './tauri'

export type ProviderKind = 'proxies' | 'rules'
export interface ResourceRow {
  name: string
  count: number | null
  vehicle: string | null
  updated: string | null
}
export const listProviders = (kind: ProviderKind): Promise<ResourceRow[]> =>
  invokeCommand('list_providers', { kind })
export const updateResource = (kind: ProviderKind | 'geo', name?: string): Promise<void> =>
  invokeCommand('update_resource', { kind, name })
export const applyRuntimeSettings = (
  patch: Partial<IPublicMihomoConfig>
): Promise<IPublicMihomoConfig> => invokeCommand('apply_runtime_settings', { patch })
export const setSectionControl = (
  section: 'controlDns' | 'controlSniff',
  enabled: boolean
): Promise<IAppConfig> => invokeCommand('set_section_control', { section, enabled })
export const downloadOverride = (url: string): Promise<string> =>
  invokeCommand('download_override', { url })
export function ruleLines(text: string): string[] {
  return text
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean)
}
