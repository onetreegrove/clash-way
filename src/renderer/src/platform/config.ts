/* global IAppConfig, IMihomoConfig, IProfileConfig, IOverrideConfig */

import { invokeCommand } from '@renderer/platform/tauri'

export function getAppConfig(): Promise<IAppConfig> {
  return invokeCommand<IAppConfig>('get_app_config')
}

export function patchAppConfig(patch: Partial<IAppConfig>): Promise<IAppConfig> {
  return invokeCommand<IAppConfig>('patch_app_config', { patch })
}

export function getControledMihomoConfig(): Promise<Partial<IPublicMihomoConfig>> {
  return invokeCommand<Partial<IPublicMihomoConfig>>('get_controled_mihomo_config')
}

export function patchControledMihomoConfig(
  patch: Partial<IPublicMihomoConfig>
): Promise<Partial<IPublicMihomoConfig>> {
  return invokeCommand<Partial<IPublicMihomoConfig>>('patch_controled_mihomo_config', { patch })
}

export function getProfileConfig(): Promise<IProfileConfig> {
  return invokeCommand<IProfileConfig>('get_profile_config')
}

export function setProfileConfig(config: IProfileConfig): Promise<IProfileConfig> {
  return invokeCommand<IProfileConfig>('set_profile_config', { config })
}

export function getOverrideConfig(): Promise<IOverrideConfig> {
  return invokeCommand<IOverrideConfig>('get_override_config')
}

export function setOverrideConfig(config: IOverrideConfig): Promise<IOverrideConfig> {
  return invokeCommand<IOverrideConfig>('set_override_config', { config })
}
