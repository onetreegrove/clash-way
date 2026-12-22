import { useEffect } from 'react'
import useSWR from 'swr'
import { getCoreState, listenCoreState } from '@renderer/platform/core'
import { manageListenerRegistration } from '@renderer/platform/tauri'

export function useCoreState() {
  const result = useSWR('getCoreState', getCoreState, { refreshInterval: 10_000 })
  const { mutate } = result
  useEffect(
    () =>
      manageListenerRegistration(
        listenCoreState((snapshot) => {
          void mutate(snapshot, false)
        }),
        'mihomo://state-changed'
      ),
    [mutate]
  )
  return result
}
