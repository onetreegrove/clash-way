import { beforeEach, describe, expect, it, vi } from 'vitest'

const { unlisten } = vi.hoisted(() => ({
  unlisten: vi.fn()
}))

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn()
}))

vi.mock('@tauri-apps/api/event', () => ({
  emit: vi.fn(),
  listen: vi.fn(async (_event, handler) => {
    handler({ payload: { up: 1 } })
    return unlisten
  })
}))

import { emitEvent, invokeCommand, listenToEvent, manageListenerRegistration } from './tauri'
import { invoke } from '@tauri-apps/api/core'
import { emit, listen } from '@tauri-apps/api/event'

beforeEach(() => {
  vi.clearAllMocks()
})

describe('invokeCommand', () => {
  it('forwards the command name and argument object to Tauri', async () => {
    vi.mocked(invoke).mockResolvedValueOnce({ version: '1.9.6', platform: 'darwin' })

    await expect(invokeCommand('get_app_info', { force: true })).resolves.toEqual({
      version: '1.9.6',
      platform: 'darwin'
    })

    expect(invoke).toHaveBeenCalledWith('get_app_info', { force: true })
  })
})

describe('event bridge', () => {
  it('emits the original event name and payload', async () => {
    await emitEvent('config://app-changed', { theme: 'dark' })

    expect(emit).toHaveBeenCalledWith('config://app-changed', { theme: 'dark' })
  })

  it('passes event payloads to the handler and returns the native unlisten function', async () => {
    const handler = vi.fn()

    const removeListener = await listenToEvent('mihomo://traffic', handler)

    expect(listen).toHaveBeenCalledWith('mihomo://traffic', expect.any(Function))
    expect(handler).toHaveBeenCalledWith({ up: 1 })
    expect(removeListener).toBe(unlisten)

    removeListener()

    expect(unlisten).toHaveBeenCalledTimes(1)
  })

  it('handles listener registration failures without an unhandled rejection', async () => {
    const error = new Error('listener unavailable')
    const consoleError = vi.spyOn(console, 'error').mockImplementation(() => undefined)

    const dispose = manageListenerRegistration(Promise.reject(error), 'mihomo://connections')
    await Promise.resolve()

    expect(consoleError).toHaveBeenCalledWith(
      '[Tauri] failed to register listener for mihomo://connections',
      error
    )
    expect(() => dispose()).not.toThrow()
    consoleError.mockRestore()
  })

  it('cleans up a listener that finishes registering after disposal', async () => {
    let resolveRegistration!: (cleanup: () => void) => void
    const cleanup = vi.fn()
    const registration = new Promise<() => void>((resolve) => {
      resolveRegistration = resolve
    })

    const dispose = manageListenerRegistration(registration, 'mihomo://logs')
    dispose()
    resolveRegistration(cleanup)
    await Promise.resolve()

    expect(cleanup).toHaveBeenCalledTimes(1)
  })
})
