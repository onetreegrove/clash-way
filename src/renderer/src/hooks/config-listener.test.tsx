import { render, waitFor } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

vi.mock('@renderer/utils/ipc', () => ({
  emitIpc: vi.fn(),
  listenIpc: vi.fn()
}))

vi.mock('@renderer/platform/config', () => ({
  getControledMihomoConfig: vi.fn(),
  patchControledMihomoConfig: vi.fn()
}))

vi.mock('react-i18next', () => ({
  useTranslation: () => ({ t: (key: string) => key })
}))

import { getControledMihomoConfig } from '@renderer/platform/config'
import { listenIpc } from '@renderer/utils/ipc'
import { createConfigContext } from './create-config-context'
import { ControledMihomoConfigProvider } from './use-controled-mihomo-config'

function deferred<T>(): { promise: Promise<T>; resolve: (value: T) => void } {
  let resolve!: (value: T) => void
  const promise = new Promise<T>((resolvePromise) => {
    resolve = resolvePromise
  })

  return { promise, resolve }
}

describe('configuration listener setup', () => {
  it('does not leave an unhandled rejection when a generic config listener cannot register', async () => {
    const { Provider } = createConfigContext({
      swrKey: 'generic-config-listener-test',
      fetcher: async () => ({ value: true }),
      ipcEvent: 'config://generic-changed'
    })
    const unhandledRejection = vi.fn()
    window.addEventListener('unhandledrejection', unhandledRejection)
    vi.mocked(listenIpc).mockRejectedValueOnce(new Error('listener unavailable'))

    try {
      render(
        <Provider>
          <div />
        </Provider>
      )

      await waitFor(() => expect(listenIpc).toHaveBeenCalledTimes(1))
      await Promise.resolve()

      expect(unhandledRejection).not.toHaveBeenCalled()
    } finally {
      window.removeEventListener('unhandledrejection', unhandledRejection)
    }
  })

  it('does not leave an unhandled rejection when the Mihomo config listener cannot register', async () => {
    const unhandledRejection = vi.fn()
    window.addEventListener('unhandledrejection', unhandledRejection)
    vi.mocked(getControledMihomoConfig).mockResolvedValueOnce({})
    vi.mocked(listenIpc).mockRejectedValueOnce(new Error('listener unavailable'))

    try {
      render(
        <ControledMihomoConfigProvider>
          <div />
        </ControledMihomoConfigProvider>
      )

      await waitFor(() => expect(listenIpc).toHaveBeenCalledTimes(1))
      await Promise.resolve()

      expect(unhandledRejection).not.toHaveBeenCalled()
    } finally {
      window.removeEventListener('unhandledrejection', unhandledRejection)
    }
  })

  it('cleans up a generic config listener that resolves after the provider unmounts', async () => {
    const { Provider } = createConfigContext({
      swrKey: 'generic-config-late-listener-test',
      fetcher: async () => ({ value: true }),
      ipcEvent: 'config://generic-changed'
    })
    const pendingListener = deferred<() => void>()
    const cleanup = vi.fn()
    vi.mocked(listenIpc).mockReturnValueOnce(pendingListener.promise)

    const { unmount } = render(
      <Provider>
        <div />
      </Provider>
    )

    await waitFor(() => expect(listenIpc).toHaveBeenCalledTimes(1))
    unmount()
    pendingListener.resolve(cleanup)

    await waitFor(() => expect(cleanup).toHaveBeenCalledTimes(1))
  })
})
