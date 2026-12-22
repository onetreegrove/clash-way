import { invokeCommand } from './tauri'
import { getAppInfo } from './app-info'

export const loginItem = (enabled?: boolean): Promise<boolean> =>
  invokeCommand('login_item', { enabled })
export const setWindowShortcut = (shortcut: string): Promise<void> =>
  invokeCommand('set_window_shortcut', { shortcut })
export const setWidgetPassthrough = (ignore: boolean): Promise<void> =>
  invokeCommand('set_widget_mouse_passthrough', { ignore })
export const getVersion = async (): Promise<string> => (await getAppInfo()).version
export const getPlatform = async (): Promise<NodeJS.Platform> => (await getAppInfo()).platform
export const setNativeTheme = (theme: 'system' | 'light' | 'dark'): Promise<void> =>
  invokeCommand('set_native_theme', { theme })
export const showMainWindow = (): Promise<void> => invokeCommand('show_main_window')
export const triggerMainWindow = showMainWindow
export const closeMainWindow = (): Promise<void> => invokeCommand('close_main_window')
export const showFloatingWindow = (): Promise<void> => invokeCommand('show_floating_window')
export const closeFloatingWindow = (): Promise<void> => invokeCommand('close_floating_window')
export const setAlwaysOnTop = (alwaysOnTop: boolean): Promise<void> =>
  invokeCommand('set_always_on_top', { alwaysOnTop })
export const isAlwaysOnTop = (): Promise<boolean> => invokeCommand('is_always_on_top')
export const quitApp = (): Promise<void> => invokeCommand('quit_app')
export const getRuntimeConfig = (): Promise<IPublicMihomoConfig> =>
  invokeCommand('get_runtime_config')
export const getRuntimeConfigStr = (): Promise<string> => invokeCommand('get_runtime_config_str')
