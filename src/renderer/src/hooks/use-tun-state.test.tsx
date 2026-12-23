import { act, render, screen, waitFor } from '@testing-library/react'
import type { ReactElement } from 'react'
import { afterEach, describe, expect, it, vi } from 'vitest'

import type { TunCommandErrorDetail, TunState } from '@renderer/platform/tun'

const { getTunState, listenTunState, listenTunError } = vi.hoisted(() => ({
  getTunState: vi.fn<() => Promise<TunState>>(),
  listenTunState: vi.fn<(handler: (state: TunState) => void) => Promise<() => void>>(),
  listenTunError: vi.fn<(handler: (error: TunCommandErrorDetail) => void) => Promise<() => void>>()
}))

vi.mock('@renderer/platform/tun', () => ({
  getTunState,
  listenTunState,
  listenTunError
}))

import { applyAppInfo } from '@renderer/utils/init'
import { useTunState } from './use-tun-state'

const initialState: TunState = {
  desiredEnabled: false,
  effectiveEnabled: false,
  authorizationState: 'notAuthorized',
  transitionPhase: 'idle',
  lastError: null
}

function Probe(): ReactElement {
  const state = useTunState()
  return <output>{JSON.stringify(state)}</output>
}

afterEach(() => {
  vi.clearAllMocks()
})

describe('useTunState', () => {
  it('reads Windows TUN authorization and listens for changes', async () => {
    applyAppInfo({ platform: 'win32', version: '1.9.6' })
    try {
      getTunState.mockResolvedValueOnce(initialState)
      listenTunState.mockResolvedValueOnce(() => undefined)
      listenTunError.mockResolvedValueOnce(() => undefined)
      render(<Probe />)
      await waitFor(() => expect(screen.getByRole('status')).toHaveTextContent('notAuthorized'))
      expect(listenTunState).toHaveBeenCalledOnce()
      expect(listenTunError).toHaveBeenCalledOnce()
    } finally {
      applyAppInfo({ platform: 'darwin', version: '1.9.6' })
    }
  })

  it('loads the authoritative state and applies committed state events', async () => {
    let stateHandler: ((state: TunState) => void) | undefined
    getTunState.mockResolvedValueOnce(initialState)
    listenTunState.mockImplementationOnce(async (handler) => {
      stateHandler = handler
      return () => undefined
    })
    listenTunError.mockResolvedValueOnce(() => undefined)

    render(<Probe />)
    await waitFor(() => expect(screen.getByRole('status')).toHaveTextContent('notAuthorized'))

    const committedState: TunState = {
      ...initialState,
      desiredEnabled: true,
      effectiveEnabled: true,
      authorizationState: 'authorized'
    }
    await act(async () => stateHandler?.(committedState))

    expect(screen.getByRole('status')).toHaveTextContent('"effectiveEnabled":true')
    expect(getTunState).toHaveBeenCalledTimes(1)
  })

  it('attaches a typed error to the current state without changing effective state', async () => {
    let errorHandler: ((error: TunCommandErrorDetail) => void) | undefined
    getTunState.mockResolvedValueOnce(initialState)
    listenTunState.mockResolvedValueOnce(() => undefined)
    listenTunError.mockImplementationOnce(async (handler) => {
      errorHandler = handler
      return () => undefined
    })

    render(<Probe />)
    await waitFor(() => expect(screen.getByRole('status')).toHaveTextContent('notAuthorized'))

    const error: TunCommandErrorDetail = {
      code: 'authorizationCancelled',
      message: 'authorization cancelled',
      rollbackStatus: 'notAttempted',
      uncertain: false
    }
    await act(async () => errorHandler?.(error))

    const rendered = screen.getByRole('status').textContent ?? ''
    expect(rendered).toContain('authorizationCancelled')
    expect(rendered).toContain('"effectiveEnabled":false')
  })

  it('cleans up listeners that resolve after unmount', async () => {
    let resolveState!: (cleanup: () => void) => void
    let resolveError!: (cleanup: () => void) => void
    const stateCleanup = vi.fn()
    const errorCleanup = vi.fn()
    getTunState.mockResolvedValueOnce(initialState)
    listenTunState.mockReturnValueOnce(
      new Promise((resolve) => {
        resolveState = resolve
      })
    )
    listenTunError.mockReturnValueOnce(
      new Promise((resolve) => {
        resolveError = resolve
      })
    )

    const { unmount } = render(<Probe />)
    unmount()
    resolveState(stateCleanup)
    resolveError(errorCleanup)

    await waitFor(() => {
      expect(stateCleanup).toHaveBeenCalledTimes(1)
      expect(errorCleanup).toHaveBeenCalledTimes(1)
    })
  })
})
