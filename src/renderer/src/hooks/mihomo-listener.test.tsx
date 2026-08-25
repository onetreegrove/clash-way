import { act, render, screen, waitFor } from '@testing-library/react'
import type { ReactElement } from 'react'
import { SWRConfig } from 'swr'
import { afterEach, describe, expect, it, vi } from 'vitest'

vi.mock('@renderer/utils/ipc', () => ({
  listenIpc: vi.fn()
}))

vi.mock('@renderer/platform/mihomo', () => ({
  mihomoGroups: vi.fn(),
  mihomoRules: vi.fn()
}))

import { mihomoGroups, mihomoRules } from '@renderer/platform/mihomo'
import { listenIpc } from '@renderer/utils/ipc'
import { GroupsProvider } from './use-groups'
import { RulesProvider } from './use-rules'
import { useGroups } from './use-groups'
import { useRules } from './use-rules'

function deferred<T>(): { promise: Promise<T>; resolve: (value: T) => void } {
  let resolve!: (value: T) => void
  const promise = new Promise<T>((resolvePromise) => {
    resolve = resolvePromise
  })

  return { promise, resolve }
}

function GroupsProbe(): ReactElement {
  const { groups } = useGroups()
  return <div>{groups === undefined ? 'empty' : `groups:${groups.length}`}</div>
}

function RulesProbe(): ReactElement {
  const { rules } = useRules()
  return <div>{rules === undefined ? 'empty' : `rules:${rules.rules.length}`}</div>
}

afterEach(() => {
  vi.clearAllMocks()
})

describe('Mihomo controller listeners', () => {
  it('does not leave an unhandled rejection when the groups listener cannot register', async () => {
    const unhandledRejection = vi.fn()
    window.addEventListener('unhandledrejection', unhandledRejection)
    vi.mocked(mihomoGroups).mockResolvedValueOnce([])
    vi.mocked(listenIpc).mockRejectedValueOnce(new Error('listener unavailable'))

    try {
      render(
        <GroupsProvider>
          <div />
        </GroupsProvider>
      )

      await waitFor(() => expect(listenIpc).toHaveBeenCalledWith('mihomo://groups-changed', expect.any(Function)))
      await Promise.resolve()

      expect(unhandledRejection).not.toHaveBeenCalled()
    } finally {
      window.removeEventListener('unhandledrejection', unhandledRejection)
    }
  })

  it('does not leave an unhandled rejection when the rules listener cannot register', async () => {
    const unhandledRejection = vi.fn()
    window.addEventListener('unhandledrejection', unhandledRejection)
    vi.mocked(mihomoRules).mockResolvedValueOnce({ rules: [] })
    vi.mocked(listenIpc).mockRejectedValueOnce(new Error('listener unavailable'))

    try {
      render(
        <RulesProvider>
          <div />
        </RulesProvider>
      )

      await waitFor(() => expect(listenIpc).toHaveBeenCalledWith('mihomo://rules-changed', expect.any(Function)))
      await Promise.resolve()

      expect(unhandledRejection).not.toHaveBeenCalled()
    } finally {
      window.removeEventListener('unhandledrejection', unhandledRejection)
    }
  })

  it('cleans up a groups listener that resolves after unmount', async () => {
    const pendingListener = deferred<() => void>()
    const cleanup = vi.fn()
    vi.mocked(mihomoGroups).mockResolvedValueOnce([])
    vi.mocked(listenIpc).mockReturnValueOnce(pendingListener.promise)

    const { unmount } = render(
      <GroupsProvider>
        <div />
      </GroupsProvider>
    )

    await waitFor(() => expect(listenIpc).toHaveBeenCalledTimes(1))
    unmount()
    pendingListener.resolve(cleanup)

    await waitFor(() => expect(cleanup).toHaveBeenCalledTimes(1))
  })

  it('cleans up a rules listener that resolves after unmount', async () => {
    const pendingListener = deferred<() => void>()
    const cleanup = vi.fn()
    vi.mocked(mihomoRules).mockResolvedValueOnce({ rules: [] })
    vi.mocked(listenIpc).mockReturnValueOnce(pendingListener.promise)

    const { unmount } = render(
      <RulesProvider>
        <div />
      </RulesProvider>
    )

    await waitFor(() => expect(listenIpc).toHaveBeenCalledTimes(1))
    unmount()
    pendingListener.resolve(cleanup)

    await waitFor(() => expect(cleanup).toHaveBeenCalledTimes(1))
  })

  it('does not re-invoke the groups fetcher without a lifecycle refresh event', async () => {
    vi.mocked(mihomoGroups).mockResolvedValue([])
    vi.mocked(listenIpc).mockResolvedValue(() => undefined)

    render(
      <SWRConfig value={{ provider: () => new Map() }}>
        <GroupsProvider>
          <div />
        </GroupsProvider>
      </SWRConfig>
    )

    await waitFor(() => expect(mihomoGroups).toHaveBeenCalledTimes(1))
    await Promise.resolve()

    expect(mihomoGroups).toHaveBeenCalledTimes(1)
  })

  it('clears stale groups without refetching when the core becomes unavailable', async () => {
    let handler: ((payload: boolean | null) => void) | undefined
    vi.mocked(mihomoGroups).mockResolvedValueOnce([
      { name: 'Group A' } as IMihomoMixedGroup
    ])
    vi.mocked(listenIpc).mockImplementation((_event, listener) => {
      handler = listener as (payload: boolean | null) => void
      return Promise.resolve(() => undefined)
    })

    render(
      <SWRConfig value={{ provider: () => new Map() }}>
        <GroupsProvider>
          <GroupsProbe />
        </GroupsProvider>
      </SWRConfig>
    )

    await screen.findByText('groups:1')
    await act(async () => handler?.(null))

    await waitFor(() => expect(screen.getByText('empty')).toBeInTheDocument())
    expect(mihomoGroups).toHaveBeenCalledTimes(1)
  })

  it('clears stale rules without refetching when the core becomes unavailable', async () => {
    let handler: ((payload: boolean | null) => void) | undefined
    vi.mocked(mihomoRules).mockResolvedValueOnce({ rules: [] })
    vi.mocked(listenIpc).mockImplementation((_event, listener) => {
      handler = listener as (payload: boolean | null) => void
      return Promise.resolve(() => undefined)
    })

    render(
      <SWRConfig value={{ provider: () => new Map() }}>
        <RulesProvider>
          <RulesProbe />
        </RulesProvider>
      </SWRConfig>
    )

    await screen.findByText('rules:0')
    await act(async () => handler?.(null))

    await waitFor(() => expect(screen.getByText('empty')).toBeInTheDocument())
    expect(mihomoRules).toHaveBeenCalledTimes(1)
  })

  it('revalidates groups after a controller mutation event instead of clearing cached data', async () => {
    let handler: ((payload: boolean | null) => void) | undefined
    vi.mocked(mihomoGroups)
      .mockResolvedValueOnce([])
      .mockResolvedValueOnce([{ name: 'Group A' } as IMihomoMixedGroup])
    vi.mocked(listenIpc).mockImplementation((_event, listener) => {
      handler = listener as (payload: boolean | null) => void
      return Promise.resolve(() => undefined)
    })

    render(
      <SWRConfig value={{ provider: () => new Map() }}>
        <GroupsProvider>
          <GroupsProbe />
        </GroupsProvider>
      </SWRConfig>
    )

    await screen.findByText('groups:0')
    await act(async () => handler?.(true))

    await screen.findByText('groups:1')
    expect(mihomoGroups).toHaveBeenCalledTimes(2)
    expect(screen.queryByText('empty')).not.toBeInTheDocument()
  })
})
