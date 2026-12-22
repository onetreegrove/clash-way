import { platform } from '@renderer/utils/init'

// Expand only after the domain has commands, UI integration and regression coverage.
const availableCards = new Set<SiderCardKey>([
  'profile',
  'proxy',
  'rule',
  'connection',
  'log',
  'sysproxy',
  'tun',
  'mihomo',
  'dns',
  'sniff',
  'resource',
  'network',
  'usage',
  'substore',
  'override'
])
// Read platform after BootstrapGate has received native app information.
export function cardAvailable(key: SiderCardKey): boolean {
  if (platform === 'win32' && (key === 'tun' || key === 'substore')) return false
  return availableCards.has(key)
}

export const nativeProcessMetadataAvailable = false
export const overridesAvailable = true
