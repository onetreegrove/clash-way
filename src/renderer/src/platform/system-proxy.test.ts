/* global ISysProxyConfig, ISystemProxyError, ISystemProxyState */

import { describe, expect, it, vi } from 'vitest'

vi.mock('@renderer/platform/tauri', () => ({
  invokeCommand: vi.fn(),
  listenToEvent: vi.fn()
}))

import { invokeCommand, listenToEvent } from '@renderer/platform/tauri'
import {
  applySystemProxy,
  getPacPort,
  getSystemProxyState,
  listenSystemProxyError,
  listenSystemProxyState,
  normalizeSystemProxyError,
  SystemProxyCommandError,
  triggerSysProxy
} from './system-proxy'

describe('system proxy command bridge', () => {
  it('uses typed snake-case commands and named envelopes', async () => {
    const settings: ISysProxyConfig = {
      enable: true,
      host: '127.0.0.1',
      mode: 'auto',
      bypass: ['localhost'],
      pacScript: 'function FindProxyForURL() { return "DIRECT"; }'
    }
    const state: ISystemProxyState = {
      enabled: true,
      recovering: false,
      mode: 'auto',
      services: ['Wi-Fi'],
      pacPort: 45001
    }
    vi.mocked(invokeCommand)
      .mockResolvedValueOnce(state)
      .mockResolvedValueOnce(state)
      .mockResolvedValueOnce(state)
      .mockResolvedValueOnce(45001)

    await expect(applySystemProxy(settings)).resolves.toBe(state)
    await expect(triggerSysProxy(true)).resolves.toBe(state)
    await expect(getSystemProxyState()).resolves.toBe(state)
    await expect(getPacPort()).resolves.toBe(45001)

    expect(invokeCommand).toHaveBeenNthCalledWith(1, 'apply_system_proxy', { settings })
    expect(invokeCommand).toHaveBeenNthCalledWith(2, 'trigger_system_proxy', { enable: true })
    expect(invokeCommand).toHaveBeenNthCalledWith(3, 'get_system_proxy_state')
    expect(invokeCommand).toHaveBeenNthCalledWith(4, 'get_pac_port')
  })

  it('uses the system proxy state event', async () => {
    const cleanup = vi.fn()
    const handler = vi.fn()
    vi.mocked(listenToEvent).mockResolvedValue(cleanup)

    await expect(listenSystemProxyState(handler)).resolves.toBe(cleanup)
    expect(listenToEvent).toHaveBeenCalledWith('system-proxy://state-changed', handler)

    await expect(listenSystemProxyError(handler)).resolves.toBe(cleanup)
    expect(listenToEvent).toHaveBeenCalledWith('system-proxy://error', handler)
  })

  it('preserves structured rollback and actual-state details from command errors', async () => {
    const detail: ISystemProxyError = {
      code: 'networkSetupFailed',
      message: 'failed to update system proxy',
      rollbackStatus: 'failed',
      uncertain: false,
      actualSnapshot: { services: [] }
    }
    vi.mocked(invokeCommand).mockRejectedValueOnce(detail)

    const error = await triggerSysProxy(true).catch((reason: unknown) => reason)
    expect(error).toBeInstanceOf(SystemProxyCommandError)
    expect((error as SystemProxyCommandError).message).toBe(detail.message)
    expect((error as SystemProxyCommandError).detail).toBe(detail)
  })

  it('marks unstructured command failures as uncertain', () => {
    const error = normalizeSystemProxyError('networksetup unavailable')
    expect(error.detail).toEqual({
      code: 'unknown',
      message: 'networksetup unavailable',
      rollbackStatus: 'notAttempted',
      uncertain: true
    })
  })
})
