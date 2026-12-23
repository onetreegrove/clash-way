import { useTheme } from 'next-themes'
import { useCallback, useEffect, useRef, useState } from 'react'
import { useLocation, useNavigate, useRoutes } from 'react-router-dom'
import { useDraftState } from './hooks/use-draft-state'
import { cardAvailable } from './platform/features'
import { toast } from './components/base/toast'
import OutboundModeSwitcher from '@renderer/components/sider/outbound-mode-switcher'
import SysproxySwitcher from '@renderer/components/sider/sysproxy-switcher'
import TunSwitcher from '@renderer/components/sider/tun-switcher'
import { Button, Divider } from '@heroui/react'
import { IoSettings } from 'react-icons/io5'
import routes from '@renderer/routes'
import {
  DndContext,
  closestCorners,
  PointerSensor,
  useSensor,
  useSensors,
  DragEndEvent
} from '@dnd-kit/core'
import { SortableContext } from '@dnd-kit/sortable'
import ProfileCard from '@renderer/components/sider/profile-card'
import ProxyCard from '@renderer/components/sider/proxy-card'
import RuleCard from '@renderer/components/sider/rule-card'
import DNSCard from '@renderer/components/sider/dns-card'
import SniffCard from '@renderer/components/sider/sniff-card'
import OverrideCard from '@renderer/components/sider/override-card'
import ConnCard from '@renderer/components/sider/conn-card'
import LogCard from '@renderer/components/sider/log-card'
import MihomoCoreCard from '@renderer/components/sider/mihomo-core-card'
import ResourceCard from '@renderer/components/sider/resource-card'
import UpdaterButton from '@renderer/components/updater/updater-button'
import { useAppConfig } from '@renderer/hooks/use-app-config'
import {
  applyTheme,
  setNativeTheme,
  setTitleBarOverlay,
  type TitleBarOverlayOptions
} from '@renderer/utils/ipc'
import { platform } from '@renderer/utils/init'
import SubStoreCard from '@renderer/components/sider/substore-card'
import NetworkCard from '@renderer/components/sider/network-card'
import UsageCard from '@renderer/components/sider/usage-card'
import { useTrafficLogger } from '@renderer/hooks/use-traffic-logger'
import { getDriver } from '@renderer/utils/tour'
import 'driver.js/dist/driver.css'
import MihomoIcon from './components/base/mihomo-icon'
import { SIDER_CARD_ROUTES, getSiderCardByPath, mergeSiderOrder } from './utils/sider'

export { getDriver }

const App: React.FC = () => {
  const { appConfig, patchAppConfig } = useAppConfig()
  const hasAppConfig = Boolean(appConfig)
  const {
    enableTrafficLogger = true,
    appTheme = 'system',
    customTheme,
    useWindowFrame = false,
    siderWidth = 250,
    siderOrder = [
      'sysproxy',
      'tun',
      'profile',
      'proxy',
      'rule',
      'resource',
      'override',
      'connection',
      'mihomo',
      'dns',
      'sniff',
      'log',
      'substore',
      'network',
      'usage'
    ],
    lastSelectedSiderCard = 'proxy'
  } = appConfig || {}
  useTrafficLogger(hasAppConfig && enableTrafficLogger)
  const narrowWidth = platform === 'darwin' ? 70 : 60
  const [order, setOrder] = useDraftState(appConfig?.siderOrder, () => mergeSiderOrder(siderOrder))
  const [siderWidthValue, setSiderWidthValue] = useDraftState(siderWidth, (width) => width)
  const siderWidthValueRef = useRef(siderWidthValue)
  const [resizing, setResizing] = useState(false)
  const resizingRef = useRef(resizing)
  const sensors = useSensors(useSensor(PointerSensor))
  const { setTheme, systemTheme } = useTheme()
  const navigate = useNavigate()
  const location = useLocation()
  const page = useRoutes(routes)

  const setTitlebar = useCallback((): void => {
    if (!useWindowFrame && platform === 'linux') {
      const options = { height: 48 } as TitleBarOverlayOptions
      try {
        options.color = window.getComputedStyle(document.documentElement).backgroundColor
        options.symbolColor = window.getComputedStyle(document.documentElement).color
        setTitleBarOverlay(options)
      } catch {
        // ignore
      }
    }
  }, [useWindowFrame])

  useEffect(() => {
    if (!hasAppConfig) return
    const currentSiderCard = getSiderCardByPath(location.pathname)
    if (!currentSiderCard || currentSiderCard === lastSelectedSiderCard) return
    patchAppConfig({ lastSelectedSiderCard: currentSiderCard })
  }, [hasAppConfig, lastSelectedSiderCard, location.pathname, patchAppConfig])

  useEffect(() => {
    siderWidthValueRef.current = siderWidthValue
    resizingRef.current = resizing
  }, [siderWidthValue, resizing])

  const onResizeEnd = useCallback((): void => {
    if (resizingRef.current) {
      setResizing(false)
      patchAppConfig({ siderWidth: siderWidthValueRef.current })
    }
  }, [patchAppConfig])

  useEffect(() => {
    void setNativeTheme(appTheme).catch((error: unknown) => toast.error(String(error)))
    setTheme(appTheme)
    setTitlebar()
  }, [appTheme, systemTheme, setTheme, setTitlebar])

  useEffect(() => {
    applyTheme(customTheme || 'default.css')
      .then(() => {
        setTitlebar()
      })
      .catch((error: unknown) => toast.error(String(error)))
  }, [customTheme, setTitlebar])

  useEffect(() => {
    window.addEventListener('mouseup', onResizeEnd)
    return (): void => window.removeEventListener('mouseup', onResizeEnd)
  }, [onResizeEnd])

  const onDragEnd = async (event: DragEndEvent): Promise<void> => {
    const { active, over } = event
    const activeId = active.id as SiderCardKey
    if (over) {
      if (active.id !== over.id) {
        const overId = over.id as SiderCardKey
        const newOrder = order.slice()
        const activeIndex = newOrder.indexOf(activeId)
        const overIndex = newOrder.indexOf(overId)
        if (activeIndex === -1 || overIndex === -1) return
        newOrder.splice(activeIndex, 1)
        newOrder.splice(overIndex, 0, activeId)
        setOrder(newOrder)
        await patchAppConfig({ siderOrder: newOrder })
        return
      }
    }
    const dest = SIDER_CARD_ROUTES[activeId]
    if (dest) navigate(dest)
  }

  const componentMap: Record<SiderCardKey, React.FC<{ iconOnly?: boolean }>> = {
    sysproxy: SysproxySwitcher,
    tun: TunSwitcher,
    profile: ProfileCard,
    proxy: ProxyCard,
    mihomo: MihomoCoreCard,
    connection: ConnCard,
    dns: DNSCard,
    sniff: SniffCard,
    log: LogCard,
    rule: RuleCard,
    resource: ResourceCard,
    override: OverrideCard,
    substore: SubStoreCard,
    network: NetworkCard,
    usage: UsageCard
  }

  return (
    <div
      onMouseMove={(e) => {
        if (!resizing) return
        if (e.clientX <= 150) {
          setSiderWidthValue(narrowWidth)
        } else if (e.clientX <= 250) {
          setSiderWidthValue(250)
        } else if (e.clientX >= 400) {
          setSiderWidthValue(400)
        } else {
          setSiderWidthValue(e.clientX)
        }
      }}
      className={`w-full h-screen flex ${resizing ? 'cursor-ew-resize' : ''}`}
    >
      {siderWidthValue === narrowWidth ? (
        <div style={{ width: `${narrowWidth}px` }} className="side h-full">
          <div className="app-drag flex justify-center items-center z-40 bg-transparent h-12.25">
            <UpdaterButton iconOnly>
              {platform !== 'darwin' && <MihomoIcon className="h-8 leading-8 text-lg mx-px" />}
            </UpdaterButton>
          </div>
          <div className="h-[calc(100%-110px)] overflow-y-auto no-scrollbar">
            <div className="h-full w-full flex flex-col gap-2">
              {order
                .filter((key) => cardAvailable(key))
                .map((key) => {
                  const Component = componentMap[key]
                  return <Component key={key} iconOnly={true} />
                })}
            </div>
          </div>
          <div className="mt-2 flex justify-center items-center h-12">
            <Button
              size="sm"
              className="app-nodrag"
              isIconOnly
              color={location.pathname.includes('/settings') ? 'primary' : 'default'}
              variant={location.pathname.includes('/settings') ? 'solid' : 'light'}
              onPress={() => {
                navigate('/settings')
              }}
            >
              <IoSettings className="text-[20px]" />
            </Button>
          </div>
        </div>
      ) : (
        <div
          style={{ width: `${siderWidthValue}px` }}
          className="side h-full overflow-y-auto no-scrollbar"
        >
          <div className="app-drag sticky top-0 z-40 backdrop-blur bg-transparent h-12.25">
            <div
              className={`flex justify-between p-2 ${!useWindowFrame && platform === 'darwin' ? 'ml-15' : ''}`}
            >
              <div className="flex ml-1">
                <MihomoIcon className="h-8 leading-8 text-lg mx-px" />
                {platform === 'win32' ? (
                  <UpdaterButton>
                    <h3 className="text-lg font-bold leading-8">Clash Way</h3>
                  </UpdaterButton>
                ) : (
                  <h3 className="text-lg font-bold leading-8">Clash Way</h3>
                )}
              </div>
              {platform === 'darwin' && <UpdaterButton />}
              <Button
                size="sm"
                className="app-nodrag"
                isIconOnly
                color={location.pathname.includes('/settings') ? 'primary' : 'default'}
                variant={location.pathname.includes('/settings') ? 'solid' : 'light'}
                onPress={() => {
                  navigate('/settings')
                }}
              >
                <IoSettings className="text-[20px]" />
              </Button>
            </div>
          </div>
          <div className="mt-2 mx-2">
            <OutboundModeSwitcher />
          </div>
          <div style={{ overflowX: 'clip' }}>
            <DndContext sensors={sensors} collisionDetection={closestCorners} onDragEnd={onDragEnd}>
              <div className="grid grid-cols-2 gap-2 m-2">
                <SortableContext items={order}>
                  {order
                    .filter((key) => cardAvailable(key))
                    .map((key) => {
                      const Component = componentMap[key]
                      return <Component key={key} />
                    })}
                </SortableContext>
              </div>
            </DndContext>
          </div>
        </div>
      )}

      <div
        onMouseDown={() => {
          setResizing(true)
        }}
        style={{
          position: 'fixed',
          zIndex: 50,
          left: `${siderWidthValue - 2}px`,
          width: '5px',
          height: '100vh',
          cursor: 'ew-resize'
        }}
        className={resizing ? 'bg-primary' : ''}
      />
      <Divider orientation="vertical" />
      <div
        style={{ width: `calc(100% - ${siderWidthValue + 1}px)` }}
        className="main grow h-full overflow-y-auto"
      >
        {page}
      </div>
    </div>
  )
}

export default App
