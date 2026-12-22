import { beforeEach, describe, expect, it, vi } from 'vitest'

const { invokeCommand } = vi.hoisted(() => ({ invokeCommand: vi.fn() }))

vi.mock('./tauri', () => ({ invokeCommand }))

import { restartCore, startCore, stopCore, getCoreState, setOutboundMode } from './core'

describe('core command bridge', () => {
  beforeEach(() => invokeCommand.mockReset())

  it('uses the typed Tauri restart command', async () => {
    const snapshot = { status: 'running' }
    invokeCommand.mockResolvedValue(snapshot)

    await expect(restartCore()).resolves.toBe(snapshot)
    expect(invokeCommand).toHaveBeenCalledWith('restart_core')
  })

  it('uses named parameters for mode changes and explicit lifecycle commands', async () => {
    await getCoreState()
    await startCore()
    await stopCore()
    await setOutboundMode('global')
    expect(invokeCommand.mock.calls).toEqual([
      ['get_core_state'],
      ['start_core'],
      ['stop_core'],
      ['set_outbound_mode', { mode: 'global' }]
    ])
  })
})
