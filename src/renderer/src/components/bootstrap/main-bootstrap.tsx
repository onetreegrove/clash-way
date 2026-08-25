import MihomoIcon from '@renderer/components/base/mihomo-icon'
import { listenLegacyMigrationState } from '@renderer/platform/migration'
import { manageListenerRegistration } from '@renderer/platform/tauri'
import { recoverTunOnWebviewReady } from '@renderer/platform/tun'
import React, { useEffect } from 'react'

export default function MainBootstrap(): React.JSX.Element {
  useEffect(() => {
    const recover = (): void => {
      void recoverTunOnWebviewReady().catch(() => undefined)
    }
    const dispose = manageListenerRegistration(
      listenLegacyMigrationState((state) => {
        if (state.status === 'completed' || state.decision === 'no_source') {
          recover()
        }
      }),
      'migration://state-changed'
    )
    recover()
    return dispose
  }, [])

  return (
    <main className="flex h-screen w-screen flex-col items-center justify-center gap-3">
      <MihomoIcon className="h-16 w-16" />
      <h1 className="text-xl font-semibold">Clash Way</h1>
    </main>
  )
}
