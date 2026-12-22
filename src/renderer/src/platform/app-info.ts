import { invokeCommand } from './tauri'

export interface AppInfo {
  version: string
  platform: 'darwin' | 'win32'
}

export function getAppInfo(): Promise<AppInfo> {
  return invokeCommand<AppInfo>('get_app_info')
}
