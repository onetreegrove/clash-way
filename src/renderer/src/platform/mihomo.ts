/* global IMihomoDelay, IMihomoGroupDelay, IMihomoMixedGroup, IMihomoProxy, IMihomoRulesInfo, IMihomoVersion */

import { invokeCommand, listenToEvent, type EventHandler } from '@renderer/platform/tauri'

export type MihomoStreamPayload<T> = T | null

export function listenMihomoTraffic(
  handler: EventHandler<MihomoStreamPayload<IMihomoTrafficInfo>>
): Promise<() => void> {
  return listenToEvent('mihomo://traffic', handler)
}

export function listenMihomoMemory(
  handler: EventHandler<MihomoStreamPayload<IMihomoMemoryInfo>>
): Promise<() => void> {
  return listenToEvent('mihomo://memory', handler)
}

export function listenMihomoLogs(
  handler: EventHandler<MihomoStreamPayload<IMihomoLogInfo>>
): Promise<() => void> {
  return listenToEvent('mihomo://logs', handler)
}

export function listenMihomoConnections(
  handler: EventHandler<MihomoStreamPayload<IMihomoConnectionsInfo>>
): Promise<() => void> {
  return listenToEvent('mihomo://connections', handler)
}

export function mihomoVersion(): Promise<IMihomoVersion> {
  return invokeCommand<IMihomoVersion>('mihomo_version')
}

export function mihomoGroups(): Promise<IMihomoMixedGroup[]> {
  return invokeCommand<IMihomoMixedGroup[]>('mihomo_groups')
}

export function mihomoRules(): Promise<IMihomoRulesInfo> {
  return invokeCommand<IMihomoRulesInfo>('mihomo_rules')
}

export function mihomoChangeProxy(group: string, proxy: string): Promise<IMihomoProxy | null> {
  return invokeCommand<IMihomoProxy | null>('mihomo_change_proxy', { group, proxy })
}

export function mihomoUnfixedProxy(group: string): Promise<IMihomoProxy | null> {
  return invokeCommand<IMihomoProxy | null>('mihomo_unfixed_proxy', { group })
}

export function mihomoCloseConnection(id: string): Promise<void> {
  return invokeCommand<void>('mihomo_close_connection', { id })
}

export function mihomoCloseAllConnections(): Promise<void> {
  return invokeCommand<void>('mihomo_close_all_connections')
}

export function mihomoRulesDisable(rules: Record<string, boolean>): Promise<void> {
  return invokeCommand<void>('mihomo_rules_disable', { rules })
}

export function mihomoProxyDelay(
  proxy: string,
  url?: string,
  timeout?: number
): Promise<IMihomoDelay> {
  return invokeCommand<IMihomoDelay>(
    'mihomo_proxy_delay',
    delayArguments('proxy', proxy, url, timeout)
  )
}

export function mihomoGroupDelay(
  group: string,
  url?: string,
  timeout?: number
): Promise<IMihomoGroupDelay> {
  return invokeCommand<IMihomoGroupDelay>(
    'mihomo_group_delay',
    delayArguments('group', group, url, timeout)
  )
}

function delayArguments(
  identifier: 'proxy' | 'group',
  value: string,
  url?: string,
  timeout?: number
): Record<string, string | number> {
  return {
    [identifier]: value,
    ...(url === undefined ? {} : { url }),
    ...(timeout === undefined ? {} : { timeout })
  }
}
