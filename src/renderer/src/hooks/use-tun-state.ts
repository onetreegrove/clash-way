import { cardAvailable } from '@renderer/platform/features'
import { useEffect, useState } from 'react'
import {
  getTunState,
  listenTunError,
  listenTunState,
  type TunCommandErrorDetail,
  type TunState
} from '@renderer/platform/tun'
import { manageListenerRegistration } from '@renderer/platform/tauri'

export function useTunState(): TunState | null {
  const [state, setState] = useState<TunState | null>(null)

  useEffect(() => {
    if (!cardAvailable('tun')) return
    let mounted = true
    let received = false
    void getTunState()
      .then((next) => {
        if (mounted && !received) setState(next)
      })
      .catch(() => undefined)
    const onState = (next: TunState): void => {
      received = true
      if (mounted) setState(next)
    }
    const onError = (error: TunCommandErrorDetail): void => {
      received = true
      if (!mounted) return
      setState((previous) =>
        previous
          ? { ...previous, lastError: error }
          : {
              desiredEnabled: false,
              effectiveEnabled: false,
              authorizationState: 'failed',
              transitionPhase: 'idle',
              lastError: error
            }
      )
    }
    const disposeState = manageListenerRegistration(listenTunState(onState), 'tun://state-changed')
    const disposeError = manageListenerRegistration(listenTunError(onError), 'tun://state-error')
    return () => {
      mounted = false
      disposeState()
      disposeError()
    }
  }, [])

  return state
}
