import { beforeEach, describe, expect, it, vi } from 'vitest'

const { invokeCommand } = vi.hoisted(() => ({ invokeCommand: vi.fn() }))

vi.mock('./tauri', () => ({ invokeCommand }))

import { restartCore } from './core'

describe('core command bridge', () => {
  beforeEach(() => invokeCommand.mockReset())

  it('uses the typed Tauri restart command', async () => {
    const snapshot = { status: 'running' }
    invokeCommand.mockResolvedValue(snapshot)

    await expect(restartCore()).resolves.toBe(snapshot)
    expect(invokeCommand).toHaveBeenCalledWith('restart_core')
  })
})
