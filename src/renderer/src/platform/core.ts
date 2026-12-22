import { invokeCommand, listenToEvent, type EventHandler } from '@renderer/platform/tauri'

export type CoreStatus =
  | 'stopped'
  | 'starting'
  | 'running'
  | 'stopping'
  | 'restart_pending'
  | 'failed'

export interface CoreSnapshot {
  status: CoreStatus
  data_dir: string
  runtime_dir: string
  runtime_config_path: string
  restart_count: number
  last_error: string | null
}

export function restartCore(): Promise<CoreSnapshot> {
  return invokeCommand<CoreSnapshot>('restart_core')
}

export const getCoreState = (): Promise<CoreSnapshot> => invokeCommand('get_core_state')
export const startCore = (): Promise<CoreSnapshot> => invokeCommand('start_core')
export const stopCore = (): Promise<CoreSnapshot> => invokeCommand('stop_core')
export const setOutboundMode = (mode: OutboundMode): Promise<Partial<IPublicMihomoConfig>> =>
  invokeCommand('set_outbound_mode', { mode })
export const listenCoreState = (handler: EventHandler<CoreSnapshot>): Promise<() => void> =>
  listenToEvent('mihomo://state-changed', handler)
