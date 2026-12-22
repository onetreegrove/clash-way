import { useEffect, useState } from 'react'
import { getSystemProxyState, listenSystemProxyState } from '@renderer/platform/system-proxy'
import { manageListenerRegistration } from '@renderer/platform/tauri'

export function useSystemProxyState(): ISystemProxyState | undefined {
  const [snapshot, setSnapshot] = useState<ISystemProxyState>()
  useEffect(() => {
    let active = true
    let received = false
    const registration = listenSystemProxyState((next) => {
      received = true
      if (active) setSnapshot(next)
    })
    const dispose = manageListenerRegistration(registration, 'system-proxy://state-changed')
    const read = (): void => {
      if (!active || received) return
      void getSystemProxyState()
        .then((state) => {
          if (active && !received) setSnapshot(state)
        })
        .catch(() => undefined)
    }
    // Subscribe first. A delayed initial read must never replace a newer event.
    void registration.then(read, read)
    return () => {
      active = false
      dispose()
    }
  }, [])
  return snapshot
}
