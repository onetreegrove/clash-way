import { beforeEach, describe, expect, it, vi } from 'vitest'

vi.mock('@renderer/platform/tauri', () => ({
  invokeCommand: vi.fn(),
  listenToEvent: vi.fn()
}))

import { invokeCommand, listenToEvent } from '@renderer/platform/tauri'
import {
  applyTunSettings,
  authorizeTunSession,
  getTunState,
  normalizeTunCommandError,
  recoverTunOnWebviewReady,
  setTunEnabled,
  listenTunError,
  listenTunState
} from './tun'

describe('TUN platform wrapper', () => {
  beforeEach(() => {
    vi.mocked(invokeCommand).mockReset()
  })

  it('uses typed named-argument commands', async () => {
    vi.mocked(invokeCommand).mockResolvedValue({})

    await getTunState()
    await authorizeTunSession()
    await setTunEnabled(true)
    await applyTunSettings({ stack: 'system', autoSetDNS: true })
    await recoverTunOnWebviewReady()

    expect(vi.mocked(invokeCommand).mock.calls).toEqual([
      ['get_tun_state'],
      ['authorize_tun_session'],
      ['set_tun_enabled', { enable: true }],
      ['apply_tun_settings', { settings: { stack: 'system', autoSetDNS: true } }],
      ['recover_tun_on_webview_ready']
    ])
  })

  it('normalizes serialized Tauri command errors', () => {
    const error = normalizeTunCommandError(
      JSON.stringify({
        code: 'migrationRequired',
        message: 'migration pending',
        rollbackStatus: 'notAttempted',
        uncertain: false
      })
    )

    expect(error.name).toBe('TunCommandError')
    expect(error.detail.code).toBe('migrationRequired')
    expect(error.detail.uncertain).toBe(false)
  })

  it('uses stable typed TUN event channels', async () => {
    const handler = vi.fn()
    const unlisten = vi.fn()
    vi.mocked(listenToEvent).mockResolvedValue(unlisten)

    await listenTunState(handler)
    await listenTunError(handler)

    expect(vi.mocked(listenToEvent).mock.calls).toEqual([
      ['tun://state-changed', handler],
      ['tun://state-error', handler]
    ])
  })
})
