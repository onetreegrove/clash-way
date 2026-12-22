import { act, render } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

vi.mock('@renderer/platform/mihomo', () => ({
  listenMihomoConnections: vi.fn()
}))

vi.mock('@renderer/utils/db', () => ({
  db: {
    addLogs: vi.fn(),
    cleanup: vi.fn()
  }
}))

import { listenMihomoConnections } from '@renderer/platform/mihomo'
import { db, type DataUsageLog } from '@renderer/utils/db'
import { useTrafficLogger } from './use-traffic-logger'

function TrafficLoggerProbe({ enabled }: { enabled: boolean }): null {
  useTrafficLogger(enabled)
  return null
}

function connectionInfo(host: string, upload: number, download: number): IMihomoConnectionsInfo {
  return {
    uploadTotal: upload,
    downloadTotal: download,
    memory: 0,
    connections: [
      {
        id: `connection-${host}`,
        start: new Date().toISOString(),
        upload,
        download,
        metadata: {
          sourceIP: '127.0.0.1',
          destinationIP: '127.0.0.2',
          host,
          process: 'test-process'
        },
        chains: ['DIRECT']
      } as IMihomoConnectionDetail
    ]
  } as IMihomoConnectionsInfo
}

function deferred<T>(): {
  promise: Promise<T>
  resolve: (value: T) => void
  reject: (reason: unknown) => void
} {
  let resolve!: (value: T) => void
  let reject!: (reason: unknown) => void
  const promise = new Promise<T>((resolvePromise, rejectPromise) => {
    resolve = resolvePromise
    reject = rejectPromise
  })
  return { promise, resolve, reject }
}

let handler: ((payload: IMihomoConnectionsInfo | null) => void) | undefined

beforeEach(() => {
  vi.useFakeTimers()
  vi.setSystemTime(new Date('2026-07-16T00:00:00Z'))
  handler = undefined
  vi.mocked(listenMihomoConnections).mockImplementation((listener) => {
    handler = listener
    return Promise.resolve(() => undefined)
  })
  vi.mocked(db.addLogs).mockResolvedValue(undefined)
  vi.mocked(db.cleanup).mockResolvedValue(undefined)
})

afterEach(() => {
  vi.clearAllMocks()
  vi.useRealTimers()
})

describe('useTrafficLogger lifecycle', () => {
  it('coalesces consecutive deltas without counting totals twice', async () => {
    render(<TrafficLoggerProbe enabled />)
    act(() => handler?.(connectionInfo('same.test', 1, 2)))
    act(() => handler?.(connectionInfo('same.test', 4, 7)))
    await vi.advanceTimersByTimeAsync(5000)
    expect(db.addLogs).toHaveBeenCalledWith([
      expect.objectContaining({ host: 'same.test', upload: 4, download: 7 })
    ])
  })
  it('does not put cleared history back on the next flush', async () => {
    render(<TrafficLoggerProbe enabled />)
    act(() => handler?.(connectionInfo('before.test', 1, 2)))
    window.dispatchEvent(new Event('traffic-clear'))
    await vi.advanceTimersByTimeAsync(5000)
    expect(db.addLogs).not.toHaveBeenCalled()
  })
  it('snapshots and flushes buffered traffic when the stream is invalidated', async () => {
    render(<TrafficLoggerProbe enabled />)
    expect(handler).toBeDefined()

    act(() => handler?.(connectionInfo('null-flush.test', 10, 20)))
    act(() => handler?.(null))

    expect(db.addLogs).toHaveBeenCalledTimes(1)
    expect(vi.mocked(db.addLogs).mock.calls[0][0]).toEqual([
      expect.objectContaining({ host: 'null-flush.test', upload: 10, download: 20 })
    ])
  })

  it('snapshots and best-effort flushes buffered traffic on unmount', async () => {
    const { unmount } = render(<TrafficLoggerProbe enabled />)
    act(() => handler?.(connectionInfo('unmount-flush.test', 30, 40)))

    unmount()

    expect(db.addLogs).toHaveBeenCalledTimes(1)
    expect(vi.mocked(db.addLogs).mock.calls[0][0]).toEqual([
      expect.objectContaining({ host: 'unmount-flush.test', upload: 30, download: 40 })
    ])
  })

  it('snapshots and best-effort flushes buffered traffic when logging is disabled', () => {
    const { rerender } = render(<TrafficLoggerProbe enabled />)
    act(() => handler?.(connectionInfo('disable-flush.test', 35, 45)))

    rerender(<TrafficLoggerProbe enabled={false} />)

    expect(db.addLogs).toHaveBeenCalledTimes(1)
    expect(vi.mocked(db.addLogs).mock.calls[0][0]).toEqual([
      expect.objectContaining({ host: 'disable-flush.test', upload: 35, download: 45 })
    ])
  })

  it('requeues a failed flush for the current run and retries the same batch', async () => {
    vi.mocked(db.addLogs)
      .mockRejectedValueOnce(new Error('database unavailable'))
      .mockResolvedValueOnce(undefined)
    const consoleError = vi.spyOn(console, 'error').mockImplementation(() => undefined)
    render(<TrafficLoggerProbe enabled />)
    act(() => handler?.(connectionInfo('retry.test', 50, 60)))

    await vi.advanceTimersByTimeAsync(5000)
    expect(db.addLogs).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(5000)

    expect(db.addLogs).toHaveBeenCalledTimes(2)
    expect(vi.mocked(db.addLogs).mock.calls[1][0]).toEqual(vi.mocked(db.addLogs).mock.calls[0][0])
    consoleError.mockRestore()
  })

  it('does not requeue a failed batch from an obsolete run into the new run', async () => {
    const oldFlush = deferred<void>()
    vi.mocked(db.addLogs).mockReturnValueOnce(oldFlush.promise).mockResolvedValueOnce(undefined)
    const consoleError = vi.spyOn(console, 'error').mockImplementation(() => undefined)
    const { rerender } = render(<TrafficLoggerProbe enabled />)
    act(() => handler?.(connectionInfo('old-run.test', 70, 80)))
    await vi.advanceTimersByTimeAsync(5000)
    expect(db.addLogs).toHaveBeenCalledTimes(1)

    rerender(<TrafficLoggerProbe enabled={false} />)
    rerender(<TrafficLoggerProbe enabled />)
    act(() => handler?.(connectionInfo('new-run.test', 90, 100)))
    oldFlush.reject(new Error('old run failed'))
    await Promise.resolve()
    await vi.advanceTimersByTimeAsync(5000)

    expect(db.addLogs).toHaveBeenCalledTimes(2)
    const retriedLogs = vi.mocked(db.addLogs).mock.calls[1][0] as DataUsageLog[]
    expect(retriedLogs).toEqual([
      expect.objectContaining({ host: 'new-run.test', upload: 90, download: 100 })
    ])
    expect(retriedLogs).not.toEqual(
      expect.arrayContaining([expect.objectContaining({ host: 'old-run.test' })])
    )
    consoleError.mockRestore()
  })
})
