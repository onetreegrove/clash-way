import { act, render, screen, waitFor } from '@testing-library/react'
import type { ReactNode } from 'react'
import { beforeEach, describe, expect, it, vi } from 'vitest'

vi.mock('@renderer/platform/mihomo', () => ({
  listenMihomoLogs: vi.fn()
}))

vi.mock('@renderer/components/base/base-page', () => ({
  default: ({ children }: { children: ReactNode }) => <main>{children}</main>
}))

vi.mock('@renderer/components/logs/log-item', () => ({
  default: ({ payload }: { payload: string }) => <div>{payload}</div>
}))

vi.mock('@heroui/react', () => ({
  Button: ({ children, onPress }: { children: ReactNode; onPress?: () => void }) => (
    <button onClick={onPress}>{children}</button>
  ),
  Divider: () => <hr />,
  Input: () => <input />
}))

vi.mock('react-virtuoso', () => ({
  Virtuoso: ({
    data,
    itemContent
  }: {
    data: IMihomoLogInfo[]
    itemContent: (index: number, log: IMihomoLogInfo) => ReactNode
  }) => (
    <div>
      {data.map((log, index) => (
        <div key={index}>{itemContent(index, log)}</div>
      ))}
    </div>
  )
}))

vi.mock('react-i18next', () => ({
  useTranslation: () => ({ t: (key: string) => key })
}))

import { listenMihomoLogs } from '@renderer/platform/mihomo'
import Logs from './logs'

function deferred<T>(): { promise: Promise<T>; resolve: (value: T) => void } {
  let resolve!: (value: T) => void
  const promise = new Promise<T>((resolvePromise) => {
    resolve = resolvePromise
  })
  return { promise, resolve }
}

beforeEach(() => {
  vi.clearAllMocks()
  localStorage.clear()
})

describe('realtime logs consumer', () => {
  it('clears cached logs on null invalidation', async () => {
    let handler: ((payload: IMihomoLogInfo | null) => void) | undefined
    vi.mocked(listenMihomoLogs).mockImplementation((listener) => {
      handler = listener
      return Promise.resolve(() => undefined)
    })
    render(<Logs />)
    await waitFor(() => expect(handler).toBeDefined())

    act(() => handler?.({ type: 'info', payload: 'ready' }))
    expect(await screen.findByText('ready')).toBeInTheDocument()

    act(() => handler?.(null))
    await waitFor(() => expect(screen.queryByText('ready')).not.toBeInTheDocument())
  })

  it('cleans up a listener whose registration resolves after unmount', async () => {
    const pending = deferred<() => void>()
    const cleanup = vi.fn()
    vi.mocked(listenMihomoLogs).mockReturnValueOnce(pending.promise)

    const { unmount } = render(<Logs />)
    await waitFor(() => expect(listenMihomoLogs).toHaveBeenCalledTimes(1))
    unmount()
    pending.resolve(cleanup)

    await waitFor(() => expect(cleanup).toHaveBeenCalledTimes(1))
  })
})
