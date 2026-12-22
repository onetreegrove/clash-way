import { useEffect, useMemo, useState, useCallback } from 'react'
import MihomoIcon from './components/base/mihomo-icon'
import { calcTraffic } from './utils/calc'
import { showMainWindow } from './platform/desktop'
import { toast } from './components/base/toast'
import { getSystemProxyState, listenSystemProxyState } from './platform/system-proxy'
import { listenMihomoTraffic } from './platform/mihomo'
import { manageListenerRegistration } from './platform/tauri'
import { useAppConfig } from './hooks/use-app-config'
import { useTunState } from './hooks/use-tun-state'

const FloatingApp: React.FC = () => {
  const { appConfig } = useAppConfig()
  const { spinFloatingIcon = true } = appConfig || {}
  const [sysProxyEnabled, setSysProxyEnabled] = useState(false)
  const tunEnabled = useTunState()?.effectiveEnabled ?? false

  const [upload, setUpload] = useState(0)
  const [download, setDownload] = useState(0)

  // 根据总速率计算旋转速度
  const spinSpeed = useMemo(() => {
    const total = upload + download
    if (total === 0) return 0
    if (total < 1024) return 2
    if (total < 1024 * 1024) return 3
    if (total < 1024 * 1024 * 1024) return 4
    return 5
  }, [upload, download])

  useEffect(() => {
    let active = true
    const update = (state: ISystemProxyState): void => {
      if (active) setSysProxyEnabled(state.enabled)
    }
    const dispose = manageListenerRegistration(
      listenSystemProxyState(update),
      'system-proxy://state-changed'
    )
    void getSystemProxyState()
      .then(update)
      .catch(() => undefined)
    return (): void => {
      active = false
      dispose()
    }
  }, [])

  const handleTraffic = useCallback((info: IMihomoTrafficInfo | null) => {
    setUpload(info?.up ?? 0)
    setDownload(info?.down ?? 0)
  }, [])

  useEffect(() => {
    return manageListenerRegistration(listenMihomoTraffic(handleTraffic), 'mihomo://traffic')
  }, [handleTraffic])

  return (
    <div className="app-drag h-screen w-screen overflow-hidden">
      <div className="floating-bg border border-divider flex bg-content1 h-full w-full">
        <div className="flex justify-center items-center h-full aspect-square">
          <button
            type="button"
            aria-label="Clash Way"
            title="Clash Way"
            onClick={() => {
              void showMainWindow().catch((error: unknown) => toast.error(String(error)))
            }}
            style={
              spinFloatingIcon && spinSpeed > 0
                ? {
                    animation: `floating-spin ${6 / spinSpeed}s linear infinite`
                  }
                : {}
            }
            className={`app-nodrag cursor-pointer floating-thumb ${tunEnabled ? 'bg-secondary' : sysProxyEnabled ? 'bg-primary' : 'bg-default'} hover:opacity-hover h-[calc(100%-4px)] aspect-square`}
          >
            <MihomoIcon className="floating-icon text-primary-foreground h-full leading-full text-[22px] mx-auto" />
          </button>
        </div>
        <div className="w-full overflow-hidden">
          <div className="flex flex-col justify-center h-full w-full">
            <h2 className="text-end floating-text whitespace-nowrap text-[12px] mr-2 font-bold">
              {calcTraffic(upload)}/s
            </h2>
            <h2 className="text-end floating-text whitespace-nowrap text-[12px] mr-2 font-bold">
              {calcTraffic(download)}/s
            </h2>
          </div>
        </div>
      </div>
    </div>
  )
}

export default FloatingApp
