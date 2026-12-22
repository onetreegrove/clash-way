/* global IProfileConfig, IProfileItem */

import { invokeCommand } from '@renderer/platform/tauri'

export function getCurrentProfileItem(): Promise<IProfileItem> {
  return invokeCommand<IProfileItem>('get_current_profile_item')
}

export function getProfileItem(id: string): Promise<IProfileItem> {
  return invokeCommand<IProfileItem>('get_profile_item', { id })
}

export function getProfileStr(id: string): Promise<string> {
  return invokeCommand<string>('get_profile_str', { id })
}

export function setProfileStr(id: string, content: string): Promise<void> {
  return invokeCommand<void>('set_profile_str', { id, content })
}

export function addProfileItem(item: Partial<IProfileItem>): Promise<IProfileConfig> {
  return invokeCommand<IProfileConfig>('add_profile_item', { item })
}

export function updateProfileItem(item: IProfileItem): Promise<IProfileConfig> {
  return invokeCommand<IProfileConfig>('update_profile_item', { item })
}

export function removeProfileItem(id: string): Promise<IProfileConfig> {
  return invokeCommand<IProfileConfig>('remove_profile_item', { id })
}

export function changeCurrentProfile(id: string): Promise<IProfileConfig> {
  return invokeCommand<IProfileConfig>('change_current_profile', { id })
}

const refreshing = new Map<string, Promise<IProfileConfig>>()

export function refreshProfileItem(id: string): Promise<IProfileConfig> {
  const pending = refreshing.get(id)
  if (pending) return pending
  const task = invokeCommand<IProfileConfig>('refresh_profile_item', { id }).finally(() => {
    refreshing.delete(id)
  })
  refreshing.set(id, task)
  return task
}
