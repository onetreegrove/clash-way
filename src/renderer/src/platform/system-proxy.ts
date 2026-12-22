/* global ISysProxyConfig, ISystemProxyError, ISystemProxyState */

import { invokeCommand, listenToEvent, type EventHandler } from '@renderer/platform/tauri'

export class SystemProxyCommandError extends Error {
  readonly detail: ISystemProxyError

  constructor(detail: ISystemProxyError) {
    super(detail.message)
    this.name = 'SystemProxyCommandError'
    this.detail = detail
  }
}

function isSystemProxyError(value: unknown): value is ISystemProxyError {
  if (value === null || typeof value !== 'object') return false
  const error = value as Partial<ISystemProxyError>
  return (
    typeof error.code === 'string' &&
    typeof error.message === 'string' &&
    typeof error.rollbackStatus === 'string' &&
    typeof error.uncertain === 'boolean'
  )
}

export function normalizeSystemProxyError(error: unknown): SystemProxyCommandError {
  let candidate = error
  if (typeof error === 'string') {
    try {
      candidate = JSON.parse(error)
    } catch {
      candidate = undefined
    }
  }
  if (isSystemProxyError(candidate)) return new SystemProxyCommandError(candidate)
  return new SystemProxyCommandError({
    code: 'unknown',
    message: error instanceof Error ? error.message : String(error),
    rollbackStatus: 'notAttempted',
    uncertain: true
  })
}

async function invokeSystemProxy(
  command: string,
  args?: Record<string, unknown>
): Promise<ISystemProxyState> {
  try {
    return await invokeCommand<ISystemProxyState>(command, args)
  } catch (error) {
    throw normalizeSystemProxyError(error)
  }
}

export function applySystemProxy(settings: ISysProxyConfig): Promise<ISystemProxyState> {
  return invokeSystemProxy('apply_system_proxy', { settings })
}

export function saveSystemProxySettings(settings: ISysProxyConfig): Promise<ISystemProxyState> {
  return invokeSystemProxy('save_system_proxy_settings', { settings })
}

export function triggerSysProxy(enable: boolean): Promise<ISystemProxyState> {
  return invokeSystemProxy('trigger_system_proxy', { enable })
}

export function getSystemProxyState(): Promise<ISystemProxyState> {
  return invokeCommand<ISystemProxyState>('get_system_proxy_state')
}

export function getPacPort(): Promise<number> {
  return invokeCommand<number>('get_pac_port')
}

export function listenSystemProxyState(
  handler: EventHandler<ISystemProxyState>
): Promise<() => void> {
  return listenToEvent('system-proxy://state-changed', handler)
}

export function listenSystemProxyError(
  handler: EventHandler<ISystemProxyError>
): Promise<() => void> {
  return listenToEvent('system-proxy://error', handler)
}
