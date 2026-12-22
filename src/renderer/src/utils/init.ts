import { getAppInfo, type AppInfo } from '@renderer/platform/app-info'
// const originError = console.error
// const originWarn = console.warn
// console.error = function (...args: any[]): void {
//   if (typeof args[0] === 'string' && args[0].includes('validateDOMNesting')) {
//     return
//   }
//   originError.call(console, args)
// }
// console.warn = function (...args): void {
//   if (typeof args[0] === 'string' && args[0].includes('aria-label')) {
//     return
//   }
//   originWarn.call(console, args)
// }

export let platform: NodeJS.Platform = 'darwin'
export let version = ''

export function applyAppInfo(info: AppInfo): void {
  platform = info.platform
  version = info.version
}

export async function init(): Promise<void> {
  applyAppInfo(await getAppInfo())
}
