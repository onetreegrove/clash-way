/* global IAppConfig, IMihomoConfig, IProfileConfig, IOverrideConfig */

import { describe, expect, it, vi } from 'vitest'

vi.mock('@renderer/platform/tauri', () => ({
  invokeCommand: vi.fn()
}))

import { invokeCommand } from '@renderer/platform/tauri'
import {
  getAppConfig,
  getControledMihomoConfig,
  getOverrideConfig,
  getProfileConfig,
  patchAppConfig,
  patchControledMihomoConfig,
  setOverrideConfig,
  setProfileConfig
} from './config'

describe('configuration command bridge', () => {
  it('uses no argument object for configuration reads', async () => {
    const appConfig = { appTheme: 'system' } as IAppConfig
    const mihomoConfig = { mode: 'rule' } as Partial<IMihomoConfig>
    const profileConfig: IProfileConfig = { items: [] }
    const overrideConfig: IOverrideConfig = { items: [] }
    vi.mocked(invokeCommand)
      .mockResolvedValueOnce(appConfig)
      .mockResolvedValueOnce(mihomoConfig)
      .mockResolvedValueOnce(profileConfig)
      .mockResolvedValueOnce(overrideConfig)

    await expect(getAppConfig()).resolves.toBe(appConfig)
    await expect(getControledMihomoConfig()).resolves.toBe(mihomoConfig)
    await expect(getProfileConfig()).resolves.toBe(profileConfig)
    await expect(getOverrideConfig()).resolves.toBe(overrideConfig)

    expect(invokeCommand).toHaveBeenNthCalledWith(1, 'get_app_config')
    expect(invokeCommand).toHaveBeenNthCalledWith(2, 'get_controled_mihomo_config')
    expect(invokeCommand).toHaveBeenNthCalledWith(3, 'get_profile_config')
    expect(invokeCommand).toHaveBeenNthCalledWith(4, 'get_override_config')
    expect(invokeCommand).toHaveBeenCalledTimes(4)
  })

  it('wraps app and Mihomo patches in the Rust patch envelope', async () => {
    const appPatch: Partial<IAppConfig> = { appTheme: 'dark' }
    const mihomoPatch: Partial<IMihomoConfig> = { mode: 'global' }
    const storedAppConfig = { ...appPatch } as IAppConfig
    const storedMihomoConfig = { ...mihomoPatch } as Partial<IMihomoConfig>
    vi.mocked(invokeCommand)
      .mockResolvedValueOnce(storedAppConfig)
      .mockResolvedValueOnce(storedMihomoConfig)

    await expect(patchAppConfig(appPatch)).resolves.toBe(storedAppConfig)
    await expect(patchControledMihomoConfig(mihomoPatch)).resolves.toBe(storedMihomoConfig)

    expect(invokeCommand).toHaveBeenNthCalledWith(1, 'patch_app_config', { patch: appPatch })
    expect(invokeCommand).toHaveBeenNthCalledWith(2, 'patch_controled_mihomo_config', {
      patch: mihomoPatch
    })
    expect(invokeCommand).toHaveBeenCalledTimes(2)
  })

  it('wraps profile and override replacements in the Rust config envelope', async () => {
    const profileConfig: IProfileConfig = { current: 'default', items: [] }
    const overrideConfig: IOverrideConfig = { items: [] }
    vi.mocked(invokeCommand)
      .mockResolvedValueOnce(profileConfig)
      .mockResolvedValueOnce(overrideConfig)

    await expect(setProfileConfig(profileConfig)).resolves.toBe(profileConfig)
    await expect(setOverrideConfig(overrideConfig)).resolves.toBe(overrideConfig)

    expect(invokeCommand).toHaveBeenNthCalledWith(1, 'set_profile_config', {
      config: profileConfig
    })
    expect(invokeCommand).toHaveBeenNthCalledWith(2, 'set_override_config', {
      config: overrideConfig
    })
    expect(invokeCommand).toHaveBeenCalledTimes(2)
  })
})
