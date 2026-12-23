import { lazy, Suspense, type ReactNode } from 'react'
import { Spinner } from '@heroui/react'
import { Navigate } from 'react-router-dom'
import { useAppConfig } from '@renderer/hooks/use-app-config'
import { useProfileConfig } from '@renderer/hooks/use-profile-config'
import { cardAvailable } from '@renderer/platform/features'
import { platform } from '@renderer/utils/init'
import { getSiderCardRoute } from '@renderer/utils/sider'

const Traffic = lazy(() => import('@renderer/pages/traffic'))
const Network = lazy(() => import('@renderer/pages/network'))
const SubStore = lazy(() => import('@renderer/pages/substore'))
const Resources = lazy(() => import('@renderer/pages/resources'))
const Override = lazy(() => import('@renderer/pages/override-editor'))
const Dns = lazy(() => import('@renderer/pages/dns'))
const Sniffer = lazy(() => import('@renderer/pages/sniffer'))
const Profiles = lazy(() => import('@renderer/pages/profiles'))
const Proxies = lazy(() => import('@renderer/pages/proxies'))
const Rules = lazy(() => import('@renderer/pages/rules'))
const Logs = lazy(() => import('@renderer/pages/logs'))
const Connections = lazy(() => import('@renderer/pages/connections'))
const CoreStatus = lazy(() => import('@renderer/pages/core-status'))
const Settings = lazy(() => import('@renderer/pages/runtime-settings'))
const Sysproxy = lazy(() => import('@renderer/pages/sysproxy'))
const Tun = lazy(() => import('@renderer/pages/tun'))

const WindowsTun = lazy(() => import('@renderer/pages/windows-tun'))

function TunPage(): React.JSX.Element {
  return platform === 'win32' ? <WindowsTun /> : <Tun />
}

function PlatformPage({ card, children }: { card: SiderCardKey; children: ReactNode }): ReactNode {
  return cardAvailable(card) ? page(children) : <Navigate to="/profiles" replace />
}

export function HomeRedirect(): React.JSX.Element | null {
  const { appConfig } = useAppConfig()
  const { profileConfig } = useProfileConfig()
  if (!appConfig || !profileConfig) return null
  const card = appConfig.lastSelectedSiderCard
  const destination =
    profileConfig.current && card && cardAvailable(card) ? getSiderCardRoute(card) : '/profiles'
  return <Navigate to={destination} replace />
}

const page = (element: ReactNode): ReactNode => (
  <Suspense
    fallback={
      <div className="flex h-full items-center justify-center">
        <Spinner />
      </div>
    }
  >
    {element}
  </Suspense>
)

const routes = [
  { path: '/network', element: page(<Network />) },
  { path: '/traffic', element: page(<Traffic />) },
  {
    path: '/substore',
    element: (
      <PlatformPage card="substore">
        <SubStore />
      </PlatformPage>
    )
  },
  { path: '/dns', element: page(<Dns />) },
  { path: '/sniffer', element: page(<Sniffer />) },
  { path: '/resources', element: page(<Resources />) },
  { path: '/override', element: page(<Override />) },
  { path: '/profiles', element: page(<Profiles />) },
  { path: '/proxies', element: page(<Proxies />) },
  { path: '/rules', element: page(<Rules />) },
  { path: '/logs', element: page(<Logs />) },
  { path: '/connections', element: page(<Connections />) },
  { path: '/mihomo', element: page(<CoreStatus />) },
  { path: '/settings', element: page(<Settings />) },
  { path: '/sysproxy', element: page(<Sysproxy />) },
  {
    path: '/tun',
    element: (
      <PlatformPage card="tun">
        <TunPage />
      </PlatformPage>
    )
  },
  { path: '*', element: <HomeRedirect /> }
]

export default routes
