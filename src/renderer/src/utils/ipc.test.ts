import { describe, expect, it, vi } from 'vitest'

vi.mock('@renderer/platform/tauri', () => ({
  emitEvent: vi.fn(),
  invokeCommand: vi.fn(),
  listenToEvent: vi.fn()
}))

import { invokeCommand } from '@renderer/platform/tauri'
import { getAppName, invokeIpc } from './ipc'

describe('invokeIpc', () => {
  it('passes named Tauri parameters without positional wrapping', async () => {
    vi.mocked(invokeCommand).mockResolvedValueOnce({ version: '1.9.6', platform: 'darwin' })

    await expect(invokeIpc('get_app_info', { force: true })).resolves.toEqual({
      version: '1.9.6',
      platform: 'darwin'
    })
    expect(invokeCommand).toHaveBeenCalledWith('get_app_info', { force: true })
  })

  it('rejects unmigrated positional facade calls', async () => {
    await expect(getAppName('/Applications/Clash Party.app')).rejects.toThrow(
      "Tauri command 'getAppName' requires a migrated named argument object"
    )
  })
})
