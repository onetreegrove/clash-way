/* global IProfileConfig, IProfileItem */

import { describe, expect, it, vi } from 'vitest'

vi.mock('@renderer/platform/tauri', () => ({
  invokeCommand: vi.fn()
}))

import { invokeCommand } from '@renderer/platform/tauri'
import {
  addProfileItem,
  changeCurrentProfile,
  getCurrentProfileItem,
  getProfileItem,
  getProfileStr,
  removeProfileItem,
  setProfileStr,
  updateProfileItem
} from './profiles'

describe('profile command bridge', () => {
  it('uses explicit named envelopes for profile file and metadata operations', async () => {
    const profile = { id: 'local', type: 'local', name: 'Local' } as IProfileItem
    const index = { current: 'local', items: [profile] } as IProfileConfig
    const empty = { items: [] }
    vi.mocked(invokeCommand)
      .mockResolvedValueOnce(profile)
      .mockResolvedValueOnce(profile)
      .mockResolvedValueOnce('proxies: []\n')
      .mockResolvedValueOnce(undefined)
      .mockResolvedValueOnce(index)
      .mockResolvedValueOnce(index)
      .mockResolvedValueOnce(index)
      .mockResolvedValueOnce(empty)

    await expect(getCurrentProfileItem()).resolves.toBe(profile)
    await expect(getProfileItem('local')).resolves.toBe(profile)
    await expect(getProfileStr('local')).resolves.toBe('proxies: []\n')
    await expect(setProfileStr('local', 'proxies: []\n', 'old: true')).resolves.toBeUndefined()
    await expect(
      addProfileItem({ name: 'Local', type: 'local', file: 'proxies: []\n' })
    ).resolves.toBe(index)
    await expect(updateProfileItem(profile, profile)).resolves.toBe(index)
    await expect(changeCurrentProfile('local')).resolves.toBe(index)
    await expect(removeProfileItem('local', true)).resolves.toBe(empty)

    expect(invokeCommand).toHaveBeenNthCalledWith(1, 'get_current_profile_item')
    expect(invokeCommand).toHaveBeenNthCalledWith(2, 'get_profile_item', { id: 'local' })
    expect(invokeCommand).toHaveBeenNthCalledWith(3, 'get_profile_str', { id: 'local' })
    expect(invokeCommand).toHaveBeenNthCalledWith(4, 'set_profile_str', {
      id: 'local',
      expected: 'old: true',
      content: 'proxies: []\n'
    })
    expect(invokeCommand).toHaveBeenNthCalledWith(5, 'add_profile_item', {
      item: { name: 'Local', type: 'local', file: 'proxies: []\n' }
    })
    expect(invokeCommand).toHaveBeenNthCalledWith(6, 'update_profile_item', {
      item: profile,
      expected: profile
    })
    expect(invokeCommand).toHaveBeenNthCalledWith(7, 'change_current_profile', { id: 'local' })
    expect(invokeCommand).toHaveBeenNthCalledWith(8, 'remove_profile_item', {
      id: 'local',
      confirmLast: true
    })
  })
})
