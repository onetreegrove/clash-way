/* global IMihomoMixedGroup, IMihomoRulesInfo, IMihomoVersion */

import { describe, expect, it, vi } from 'vitest'

vi.mock('@renderer/platform/tauri', () => ({
  invokeCommand: vi.fn(),
  listenToEvent: vi.fn()
}))

import { invokeCommand, listenToEvent } from '@renderer/platform/tauri'
import {
  listenMihomoConnections,
  listenMihomoLogs,
  listenMihomoMemory,
  listenMihomoTraffic,
  mihomoChangeProxy,
  mihomoCloseAllConnections,
  mihomoCloseConnection,
  mihomoGroupDelay,
  mihomoGroups,
  mihomoProxyDelay,
  mihomoRules,
  mihomoRulesDisable,
  mihomoUnfixedProxy,
  mihomoVersion
} from './mihomo'

describe('Mihomo controller command bridge', () => {
  it('uses typed named listeners for all realtime controller streams', async () => {
    const cleanup = vi.fn()
    const traffic = vi.fn()
    const memory = vi.fn()
    const logs = vi.fn()
    const connections = vi.fn()
    vi.mocked(listenToEvent).mockResolvedValue(cleanup)

    await expect(listenMihomoTraffic(traffic)).resolves.toBe(cleanup)
    await expect(listenMihomoMemory(memory)).resolves.toBe(cleanup)
    await expect(listenMihomoLogs(logs)).resolves.toBe(cleanup)
    await expect(listenMihomoConnections(connections)).resolves.toBe(cleanup)

    expect(listenToEvent).toHaveBeenNthCalledWith(1, 'mihomo://traffic', traffic)
    expect(listenToEvent).toHaveBeenNthCalledWith(2, 'mihomo://memory', memory)
    expect(listenToEvent).toHaveBeenNthCalledWith(3, 'mihomo://logs', logs)
    expect(listenToEvent).toHaveBeenNthCalledWith(4, 'mihomo://connections', connections)
  })

  it('uses the three no-argument snake-case controller commands', async () => {
    const version: IMihomoVersion = { version: 'v1.19.0', meta: true }
    const groups: IMihomoMixedGroup[] = []
    const rules: IMihomoRulesInfo = { rules: [] }
    vi.mocked(invokeCommand)
      .mockResolvedValueOnce(version)
      .mockResolvedValueOnce(groups)
      .mockResolvedValueOnce(rules)

    await expect(mihomoVersion()).resolves.toBe(version)
    await expect(mihomoGroups()).resolves.toBe(groups)
    await expect(mihomoRules()).resolves.toBe(rules)

    expect(invokeCommand).toHaveBeenNthCalledWith(1, 'mihomo_version')
    expect(invokeCommand).toHaveBeenNthCalledWith(2, 'mihomo_groups')
    expect(invokeCommand).toHaveBeenNthCalledWith(3, 'mihomo_rules')
    expect(invokeCommand).toHaveBeenCalledTimes(3)
  })

  it('uses named Tauri arguments for controller mutations and delay tests', async () => {
    const proxy = {} as IMihomoProxy
    const delay: IMihomoDelay = { delay: 18 }
    const groupDelay: IMihomoGroupDelay = { 'Proxy A': 19 }
    vi.mocked(invokeCommand)
      .mockResolvedValueOnce(proxy)
      .mockResolvedValueOnce(proxy)
      .mockResolvedValueOnce(undefined)
      .mockResolvedValueOnce(undefined)
      .mockResolvedValueOnce(undefined)
      .mockResolvedValueOnce(delay)
      .mockResolvedValueOnce(groupDelay)

    await expect(mihomoChangeProxy('Group A', 'Proxy A')).resolves.toBe(proxy)
    await expect(mihomoUnfixedProxy('Group A')).resolves.toBe(proxy)
    await expect(mihomoCloseConnection('connection/a')).resolves.toBeUndefined()
    await expect(mihomoCloseAllConnections()).resolves.toBeUndefined()
    await expect(mihomoRulesDisable({ '0': true })).resolves.toBeUndefined()
    await expect(mihomoProxyDelay('Proxy A', 'https://example.test/delay', 2500)).resolves.toBe(
      delay
    )
    await expect(mihomoGroupDelay('Group A')).resolves.toBe(groupDelay)

    expect(invokeCommand).toHaveBeenNthCalledWith(1, 'mihomo_change_proxy', {
      group: 'Group A',
      proxy: 'Proxy A'
    })
    expect(invokeCommand).toHaveBeenNthCalledWith(2, 'mihomo_unfixed_proxy', { group: 'Group A' })
    expect(invokeCommand).toHaveBeenNthCalledWith(3, 'mihomo_close_connection', {
      id: 'connection/a'
    })
    expect(invokeCommand).toHaveBeenNthCalledWith(4, 'mihomo_close_all_connections')
    expect(invokeCommand).toHaveBeenNthCalledWith(5, 'mihomo_rules_disable', {
      rules: { '0': true }
    })
    expect(invokeCommand).toHaveBeenNthCalledWith(6, 'mihomo_proxy_delay', {
      proxy: 'Proxy A',
      url: 'https://example.test/delay',
      timeout: 2500
    })
    expect(invokeCommand).toHaveBeenNthCalledWith(7, 'mihomo_group_delay', { group: 'Group A' })
    expect(invokeCommand).toHaveBeenCalledTimes(7)
  })
})
