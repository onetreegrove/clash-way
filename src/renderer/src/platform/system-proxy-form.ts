/* global ISysProxyConfig, SysProxyMode */

export interface SystemProxyFormValues {
  enable: boolean
  host: string
  bypass: string[]
  mode: SysProxyMode
  pacScript: string
}

export function systemProxyFormValues(
  config: ISysProxyConfig | undefined,
  defaultBypass: string[],
  defaultPacScript: string
): SystemProxyFormValues {
  return {
    enable: config?.enable ?? false,
    host: config?.host ?? '',
    bypass: config?.bypass ?? defaultBypass,
    mode: config?.mode ?? 'manual',
    pacScript: config?.pacScript ?? defaultPacScript
  }
}

export function reconcileSystemProxyForm(
  current: SystemProxyFormValues,
  dirty: boolean,
  config: ISysProxyConfig | undefined,
  defaultBypass: string[],
  defaultPacScript: string
): SystemProxyFormValues {
  if (dirty) return current
  return systemProxyFormValues(config, defaultBypass, defaultPacScript)
}

export function uniqueWindowsBypass(entries: string[]): string[] {
  const seen = new Set<string>()
  return entries
    .map((entry) => entry.trim())
    .filter((entry) => {
      const key = entry.toLowerCase()
      if (!key || seen.has(key)) return false
      seen.add(key)
      return true
    })
}
