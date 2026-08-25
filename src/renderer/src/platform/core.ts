import { invokeCommand } from '@renderer/platform/tauri'

export type CoreStatus = 'stopped' | 'starting' | 'running' | 'stopping' | 'restart_pending' | 'failed'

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
