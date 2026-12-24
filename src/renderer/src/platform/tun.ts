import { invokeCommand, listenToEvent, type EventHandler } from '@renderer/platform/tauri'

export type TunAuthorizationState =
  | 'notAuthorized'
  | 'authorizing'
  | 'authorized'
  | 'authorizationLost'
  | 'cancelled'
  | 'failed'

export type TunTransitionPhase =
  | 'idle'
  | 'authorizing'
  | 'enabling'
  | 'disabling'
  | 'applyingSettings'
  | 'recoveringStartup'
  | 'rollingBack'

export type TunRollbackStatus = 'notAttempted' | 'succeeded' | 'failed'

export interface TunCommandErrorDetail {
  code: string
  message: string
  rollbackStatus: TunRollbackStatus
  uncertain: boolean
  coreSnapshot?: import('./core').CoreSnapshot
}

export class TunCommandError extends Error {
  readonly detail: TunCommandErrorDetail

  constructor(detail: TunCommandErrorDetail) {
    super(detail.message)
    this.name = 'TunCommandError'
    this.detail = detail
  }
}

export interface WindowsTunSettings {
  stack: TunStack
  mtu: number
  dnsHijack: boolean
  strictRoute: boolean
  routeExcludeAddress: string[]
}

export interface TunState {
  windowsSettings?: WindowsTunSettings | null
  windowsSettingsDamaged?: boolean
  serviceOutdated?: boolean
  serviceInstalled?: boolean
  desiredEnabled: boolean
  effectiveEnabled: boolean
  authorizationState: TunAuthorizationState
  transitionPhase: TunTransitionPhase
  lastError: TunCommandErrorDetail | null
}

export type TunStack = 'gvisor' | 'mixed' | 'system'

export interface TunSettings {
  stack?: TunStack
  autoRoute?: boolean
  autoRedirect?: boolean
  autoDetectInterface?: boolean
  dnsHijack?: string[]
  device?: string
  mtu?: number
  strictRoute?: boolean
  gso?: boolean
  gsoMaxSize?: number
  udpTimeout?: number
  endpointIndependentNat?: boolean
  routeAddressSet?: string[]
  routeExcludeAddressSet?: string[]
  routeAddress?: string[]
  routeExcludeAddress?: string[]
  includeInterface?: string[]
  excludeInterface?: string[]
  autoSetDNS?: boolean
}

function isTunCommandErrorDetail(value: unknown): value is TunCommandErrorDetail {
  if (value === null || typeof value !== 'object') return false
  const error = value as Partial<TunCommandErrorDetail>
  return (
    typeof error.code === 'string' &&
    typeof error.message === 'string' &&
    typeof error.rollbackStatus === 'string' &&
    typeof error.uncertain === 'boolean'
  )
}

export function normalizeTunCommandError(error: unknown): TunCommandError {
  let candidate = error
  if (typeof error === 'string') {
    try {
      candidate = JSON.parse(error)
    } catch {
      candidate = undefined
    }
  }
  if (isTunCommandErrorDetail(candidate)) return new TunCommandError(candidate)
  return new TunCommandError({
    code: 'unknown',
    message: error instanceof Error ? error.message : String(error),
    rollbackStatus: 'notAttempted',
    uncertain: true
  })
}

async function invokeTun(command: string, args?: Record<string, unknown>): Promise<TunState> {
  try {
    return args === undefined
      ? await invokeCommand<TunState>(command)
      : await invokeCommand<TunState>(command, args)
  } catch (error) {
    throw normalizeTunCommandError(error)
  }
}

export function getTunState(): Promise<TunState> {
  return invokeTun('get_tun_state')
}

export function repairWindowsTunSettings(): Promise<TunState> {
  return invokeTun('repair_windows_tun_settings')
}

export function applyWindowsTunSettings(settings: WindowsTunSettings): Promise<TunState> {
  return invokeTun('apply_windows_tun_settings', { settings })
}

export function manageWindowsTunService(install: boolean): Promise<TunState> {
  return invokeTun('manage_windows_tun_service', { install })
}

export function authorizeTunSession(): Promise<TunState> {
  return invokeTun('authorize_tun_session')
}

export function setTunEnabled(enable: boolean): Promise<TunState> {
  return invokeTun('set_tun_enabled', { enable })
}

export function applyTunSettings(settings: TunSettings): Promise<TunState> {
  return invokeTun('apply_tun_settings', { settings })
}

export function recoverTunOnWebviewReady(): Promise<TunState> {
  return invokeTun('recover_tun_on_webview_ready')
}

export function listenTunState(handler: EventHandler<TunState>): Promise<() => void> {
  return listenToEvent('tun://state-changed', handler)
}

export function listenTunError(handler: EventHandler<TunCommandErrorDetail>): Promise<() => void> {
  return listenToEvent('tun://state-error', handler)
}
