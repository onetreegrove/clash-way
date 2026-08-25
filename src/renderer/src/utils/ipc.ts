import {
  emitEvent,
  invokeCommand,
  listenToEvent,
  type EventHandler
} from '@renderer/platform/tauri'
import {
  getAppConfig,
  getControledMihomoConfig,
  getOverrideConfig,
  getProfileConfig,
  patchAppConfig,
  patchControledMihomoConfig,
  setOverrideConfig,
  setProfileConfig
} from '@renderer/platform/config'
import {
  mihomoChangeProxy,
  mihomoCloseAllConnections,
  mihomoCloseConnection,
  mihomoGroupDelay,
  mihomoGroups,
  mihomoProxyDelay,
  mihomoRules,
  mihomoRulesDisable,
  mihomoUnfixedProxy,
  mihomoVersion
} from '@renderer/platform/mihomo'
import {
  addProfileItem,
  changeCurrentProfile,
  getCurrentProfileItem,
  getProfileItem,
  getProfileStr,
  removeProfileItem,
  setProfileStr,
  updateProfileItem
} from '@renderer/platform/profiles'
import { triggerSysProxy } from '@renderer/platform/system-proxy'

export {
  getAppConfig,
  getControledMihomoConfig,
  getOverrideConfig,
  getProfileConfig,
  patchAppConfig,
  patchControledMihomoConfig,
  setOverrideConfig,
  setProfileConfig,
  mihomoChangeProxy,
  mihomoCloseAllConnections,
  mihomoCloseConnection,
  mihomoGroupDelay,
  mihomoGroups,
  mihomoProxyDelay,
  mihomoRules,
  mihomoRulesDisable,
  mihomoUnfixedProxy,
  mihomoVersion,
  addProfileItem,
  changeCurrentProfile,
  getCurrentProfileItem,
  getProfileItem,
  getProfileStr,
  removeProfileItem,
  setProfileStr,
  updateProfileItem,
  triggerSysProxy
}

export interface TitleBarOverlayOptions {
  height?: number
  color?: string
  symbolColor?: string
}

export function invokeIpc<T>(channel: string, args?: Record<string, unknown>): Promise<T> {
  return invokeCommand<T>(channel, args)
}

export function emitIpc<T>(channel: string, payload: T): Promise<void> {
  return emitEvent(channel, payload)
}

export function listenIpc<T>(channel: string, handler: EventHandler<T>): Promise<() => void> {
  return listenToEvent(channel, handler)
}

async function invoke<T>(channel: string, ...args: unknown[]): Promise<T> {
  if (args.length === 0) {
    return invokeIpc<T>(channel)
  }

  if (args.length === 1 && isPlainObject(args[0])) {
    return invokeIpc<T>(channel, args[0])
  }

  throw new Error(`Tauri command '${channel}' requires a migrated named argument object`)
}

function isPlainObject(value: unknown): value is Record<string, unknown> {
  if (value === null || typeof value !== 'object' || Array.isArray(value)) {
    return false
  }

  const prototype = Object.getPrototypeOf(value)
  return prototype === Object.prototype || prototype === null
}

// IPC API 类型定义
interface IpcApi {
  // Mihomo API
  mihomoProxies: () => Promise<IMihomoProxies>
  mihomoProxyProviders: () => Promise<IMihomoProxyProviders>
  mihomoUpdateProxyProviders: (name: string) => Promise<void>
  mihomoRuleProviders: () => Promise<IMihomoRuleProviders>
  mihomoUpdateRuleProviders: (name: string) => Promise<void>
  mihomoUpgradeGeo: () => Promise<void>
  mihomoUpgrade: () => Promise<void>
  mihomoUpgradeUI: () => Promise<void>
  patchMihomoConfig: (patch: Partial<IMihomoConfig>) => Promise<void>
  mihomoSmartGroupWeights: (groupName: string) => Promise<Record<string, number>>
  mihomoSmartFlushCache: (configName?: string) => Promise<void>
  getSmartOverrideContent: () => Promise<string | null>
  // AutoRun
  checkAutoRun: () => Promise<boolean>
  enableAutoRun: () => Promise<void>
  disableAutoRun: () => Promise<void>
  // Config
  resetAppConfig: () => Promise<void>
  // Profile
  addProfileUpdater: (item: IProfileItem) => Promise<void>
  removeProfileUpdater: (id: string) => Promise<void>
  // Override
  getOverrideItem: (id: string) => Promise<IOverrideItem | undefined>
  addOverrideItem: (item: Partial<IOverrideItem>) => Promise<void>
  removeOverrideItem: (id: string) => Promise<void>
  updateOverrideItem: (item: IOverrideItem) => Promise<void>
  getOverride: (id: string, ext: 'js' | 'yaml' | 'log') => Promise<string>
  setOverride: (id: string, ext: 'js' | 'yaml', str: string) => Promise<void>
  // File
  getFileStr: (path: string) => Promise<string>
  setFileStr: (path: string, str: string) => Promise<void>
  convertMrsRuleset: (path: string, behavior: string) => Promise<string>
  getRuntimeConfig: () => Promise<IMihomoConfig>
  getRuntimeConfigStr: () => Promise<string>
  getRuleStr: (id: string) => Promise<string>
  setRuleStr: (id: string, str: string) => Promise<void>
  getFilePath: (ext: string[], title?: string, filterName?: string) => Promise<string[] | undefined>
  readTextFile: (filePath: string) => Promise<string>
  readImageFileDataURL: (filePath: string) => Promise<string>
  openFile: (type: 'profile' | 'override', id: string, ext?: 'yaml' | 'js') => Promise<void>
  // Core
  restartCore: () => Promise<void>
  mihomoHotReloadConfig: () => Promise<void>
  startMonitor: () => Promise<void>
  quitWithoutCore: () => Promise<void>
  // System
  checkAdminPrivileges: () => Promise<boolean>
  checkHighPrivilegeCore: () => Promise<boolean>
  showErrorDialog: (title: string, message: string) => Promise<void>
  openUWPTool: () => Promise<void>
  getInterfaces: () => Promise<Record<string, NetworkInterfaceInfo[]>>
  setNativeTheme: (theme: 'system' | 'light' | 'dark') => Promise<void>
  copyEnv: (type: 'bash' | 'cmd' | 'powershell' | 'fish' | 'nushell') => Promise<void>
  // Update
  checkUpdate: () => Promise<IAppVersion | undefined>
  downloadAndInstallUpdate: (version: string) => Promise<void>
  getVersion: () => Promise<string>
  platform: () => Promise<NodeJS.Platform>
  fetchMihomoTags: (
    forceRefresh?: boolean
  ) => Promise<{ name: string; zipball_url: string; tarball_url: string }[]>
  installSpecificMihomoCore: (version: string) => Promise<void>
  clearMihomoVersionCache: () => Promise<void>
  // Backup
  webdavBackup: () => Promise<boolean>
  webdavRestore: (filename: string) => Promise<void>
  listWebdavBackups: () => Promise<string[]>
  webdavDelete: (filename: string) => Promise<void>
  reinitWebdavBackupScheduler: () => Promise<void>
  exportLocalBackup: () => Promise<boolean>
  importLocalBackup: () => Promise<boolean>
  // SubStore
  startSubStoreFrontendServer: () => Promise<void>
  stopSubStoreFrontendServer: () => Promise<void>
  startSubStoreBackendServer: () => Promise<void>
  stopSubStoreBackendServer: () => Promise<void>
  downloadSubStore: () => Promise<void>
  subStorePort: () => Promise<number>
  subStoreFrontendPort: () => Promise<number>
  subStoreSubs: () => Promise<ISubStoreSub[]>
  subStoreCollections: () => Promise<ISubStoreSub[]>
  // Theme
  resolveThemes: () => Promise<{ key: string; label: string; content: string }[]>
  fetchThemes: () => Promise<void>
  importThemes: (files: string[]) => Promise<void>
  readTheme: (theme: string) => Promise<string>
  writeTheme: (theme: string, css: string) => Promise<void>
  // Tray
  showTrayIcon: () => Promise<void>
  closeTrayIcon: () => Promise<void>
  updateTrayIcon: () => Promise<void>
  // Window
  showMainWindow: () => Promise<void>
  closeMainWindow: () => Promise<void>
  triggerMainWindow: () => Promise<void>
  showFloatingWindow: () => Promise<void>
  closeFloatingWindow: () => Promise<void>
  showContextMenu: () => Promise<void>
  setAlwaysOnTop: (alwaysOnTop: boolean) => Promise<void>
  isAlwaysOnTop: () => Promise<boolean>
  openDevTools: () => Promise<void>
  createHeapSnapshot: () => Promise<void>
  // Shortcut
  registerShortcut: (oldShortcut: string, newShortcut: string, action: string) => Promise<boolean>
  // Misc
  getGistUrl: () => Promise<string>
  generateGistAgeKeyPair: () => Promise<{ secretKey: string; recipient: string }>
  exportGistAgeSecretKey: () => Promise<boolean>
  fetchIPInfo: (url: string) => Promise<unknown>
  measureLatency: (url: string) => Promise<number | null>
  getImageDataURL: (url: string) => Promise<string>
  relaunchApp: () => Promise<void>
  quitApp: () => Promise<void>
}

// 使用 Proxy 自动生成 IPC 调用
const ipc = new Proxy({} as IpcApi, {
  get:
    <K extends keyof IpcApi>(_: IpcApi, channel: K) =>
    (...args: Parameters<IpcApi[K]>) =>
      invoke(channel, ...args)
})

// 导出所有 IPC 方法
export const {
  // Mihomo API
  mihomoProxies,
  mihomoProxyProviders,
  mihomoUpdateProxyProviders,
  mihomoRuleProviders,
  mihomoUpdateRuleProviders,
  mihomoUpgradeGeo,
  mihomoUpgrade,
  mihomoUpgradeUI,
  patchMihomoConfig,
  mihomoSmartGroupWeights,
  mihomoSmartFlushCache,
  getSmartOverrideContent,
  // AutoRun
  checkAutoRun,
  enableAutoRun,
  disableAutoRun,
  // Config
  resetAppConfig,
  // Profile
  addProfileUpdater,
  removeProfileUpdater,
  // Override
  getOverrideItem,
  addOverrideItem,
  removeOverrideItem,
  updateOverrideItem,
  getOverride,
  setOverride,
  // File
  getFileStr,
  setFileStr,
  convertMrsRuleset,
  getRuntimeConfig,
  getRuntimeConfigStr,
  getRuleStr,
  setRuleStr,
  getFilePath,
  readTextFile,
  readImageFileDataURL,
  openFile,
  // Core
  restartCore,
  mihomoHotReloadConfig,
  startMonitor,
  quitWithoutCore,
  // System
  checkAdminPrivileges,
  checkHighPrivilegeCore,
  showErrorDialog,
  openUWPTool,
  getInterfaces,
  setNativeTheme,
  copyEnv,
  // Update
  checkUpdate,
  downloadAndInstallUpdate,
  getVersion,
  fetchMihomoTags,
  installSpecificMihomoCore,
  clearMihomoVersionCache,
  // Backup
  webdavBackup,
  webdavRestore,
  listWebdavBackups,
  webdavDelete,
  reinitWebdavBackupScheduler,
  exportLocalBackup,
  importLocalBackup,
  // SubStore
  startSubStoreFrontendServer,
  stopSubStoreFrontendServer,
  startSubStoreBackendServer,
  stopSubStoreBackendServer,
  downloadSubStore,
  subStorePort,
  subStoreFrontendPort,
  subStoreSubs,
  subStoreCollections,
  // Theme
  resolveThemes,
  fetchThemes,
  importThemes,
  readTheme,
  writeTheme,
  // Tray
  showTrayIcon,
  closeTrayIcon,
  updateTrayIcon,
  // Window
  showMainWindow,
  closeMainWindow,
  triggerMainWindow,
  showFloatingWindow,
  closeFloatingWindow,
  showContextMenu,
  setAlwaysOnTop,
  isAlwaysOnTop,
  openDevTools,
  createHeapSnapshot,
  // Shortcut
  registerShortcut,
  // Misc
  getGistUrl,
  generateGistAgeKeyPair,
  exportGistAgeSecretKey,
  fetchIPInfo,
  measureLatency,
  getImageDataURL,
  relaunchApp,
  quitApp
} = ipc

// platform 需要重命名导出
export const getPlatform = ipc.platform

// 需要特殊处理的函数

// applyTheme: 防抖处理，避免频繁调用
let applyThemeRunning = false
let pendingTheme: string | null = null

export async function applyTheme(theme: string): Promise<void> {
  if (applyThemeRunning) {
    pendingTheme = theme
    return
  }
  applyThemeRunning = true
  try {
    await invoke<void>('applyTheme', theme)
  } finally {
    applyThemeRunning = false
    if (pendingTheme !== null) {
      const nextTheme = pendingTheme
      pendingTheme = null
      await applyTheme(nextTheme)
    }
  }
}

// setTitleBarOverlay: 需要静默处理不支持的平台
export async function setTitleBarOverlay(overlay: TitleBarOverlayOptions): Promise<void> {
  try {
    await invoke<void>('setTitleBarOverlay', overlay)
  } catch {
    // Not supported on this platform
  }
}

// getAppName: 获取应用程序名称
export async function getAppName(appPath: string): Promise<string> {
  return invoke<string>('getAppName', appPath)
}

// getIconDataURL: 获取应用图标的 Base64 数据
export async function getIconDataURL(appPath: string): Promise<string> {
  return invoke<string>('getIconDataURL', appPath)
}
