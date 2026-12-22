// Expand only after the domain has commands, UI integration and regression coverage.
export const availableCards = new Set<SiderCardKey>([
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
  'override'
])
export const automaticUpdatesAvailable = false
export const nativeProcessMetadataAvailable = false
export const overridesAvailable = true
