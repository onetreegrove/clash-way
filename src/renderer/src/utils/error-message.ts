import i18next from 'i18next'
import { platform } from './init'

// The same command can reject with a string, an Error, or a structured event.
// Match known controller messages without treating arbitrary diagnostics as i18n keys.
const messages = new Map<string, string>([
  ['profileChanged', 'profiles.changed'],
  ['Profile changed while downloading. Retry the update.', 'errors.changed'],
  [
    'profile configuration changes must use the add, update, or remove profile commands',
    'errors.changed'
  ],
  ['Overrides changed. Reload before saving.', 'errors.changed'],
  ['Preferences changed. Retry.', 'errors.changed'],
  ['Mihomo settings changed. Retry.', 'errors.changed'],
  ['No usable replacement profile', 'errors.replacement'],
  ['cannot remove the only active profile', 'errors.replacement'],
  ['A YAML profile is required', 'profiles.error.unsupportedFileType'],
  ['Cannot read selected profile', 'errors.readProfile'],
  ['Profile exceeds the 10 MiB limit', 'errors.profileSize'],
  ['Subscription exceeds 10 MiB', 'errors.profileSize'],
  ['Expected an HTTP(S) subscription URL without embedded credentials', 'errors.url'],
  ['HTTP(S) URL', 'errors.url'],
  ['Subscription download timed out', 'errors.timeout'],
  ['Subscription download failed', 'errors.download'],
  ['Subscription read failed', 'errors.download'],
  ['Invalid subscription YAML', 'errors.yaml'],
  ['Expected UTF-8 subscription YAML', 'errors.yaml'],
  ['Subscription contains no proxies or proxy providers', 'errors.emptySubscription'],
  ['Expected a proxy hostname or IP address', 'errors.host'],
  ['Unsupported system proxy mode', 'errors.mode'],
  ['Enter one bypass address per line without semicolons', 'errors.bypass'],
  ['Invalid JavaScript syntax in PAC script', 'errors.pacSyntax'],
  ['PAC script must not be empty', 'errors.pac'],
  ['PAC script must not contain NUL bytes', 'errors.pac'],
  ['start the core before enabling the system proxy', 'errors.startCore'],
  ['Start Mihomo before enabling Windows TUN.', 'errors.startCore'],
  ['Disable system proxy and TUN before changing the mixed port.', 'mihomo.portLocked'],
  ['Disable TUN before changing the mixed port.', 'mihomo.portLocked'],
  ['Invalid mixed port', 'errors.port'],
  ['system proxy requires a non-zero Mihomo mixed port', 'errors.port'],
  ['Enable the mixed port before using the TUN service.', 'errors.port'],
  ['Enable Mihomo DNS before using Windows TUN.', 'errors.tunDns'],
  ['Install or upgrade the TUN service in the Windows TUN settings.', 'errors.tunService'],
  ['Disable TUN before changing the Windows service.', 'errors.tunOff'],
  ['Repair the damaged Windows TUN settings first.', 'tun.windows.damaged'],
  ['Windows TUN settings are already valid. Reload before retrying.', 'errors.changed'],
  ['Windows authorization cancelled.', 'errors.canceled'],
  ['Invalid Windows TUN stack or MTU (1280–9000)', 'errors.mtu'],
  ['At most 32 excluded networks are supported.', 'errors.networkCount'],
  ['Use an IPv4 or IPv6 network in CIDR notation, excluding /0.', 'errors.cidr'],
  ['203.0.113.254 is reserved for local TUN route checks.', 'errors.reserved'],
  ['Mihomo controller changed during the request; retry the operation', 'errors.changed'],
  ['Wait for the core transition and retry', 'errors.busy'],
  ['Disable system proxy and stop Mihomo before restoring', 'errors.restoreBusy'],
  ['Disable system proxy before restoring', 'errors.restoreBusy'],
  ['Wrong password or damaged backup', 'errors.password'],
  ['Invalid backup', 'errors.archive'],
  ['Unsupported backup', 'errors.archive'],
  ['Profile count mismatch', 'errors.archive'],
  ['Conflicting profile ID', 'errors.archive'],
  ['Missing profile file', 'errors.archive'],
  ['Choose an .age file', 'errors.age'],
  ['Use at least 10 characters', 'extensions.passphrase'],
  ['Backup exceeds 32 MiB', 'errors.backupSize'],
  ['Backup transfer failed', 'errors.transfer'],
  ['Invalid WebDAV URL', 'errors.webdav'],
  ['Expected an HTTPS file URL without credentials', 'errors.webdav'],
  ['Invalid Gist ID or missing token', 'errors.gist'],
  ['Gist backup exceeds 700 KiB. Use local or WebDAV.', 'errors.gistSize'],
  ['Symbolic links cannot be backed up or restored', 'errors.link'],
  ['Invalid restore destination', 'errors.link']
])

export function errorMessage(error: unknown): string {
  const raw =
    error && typeof error === 'object' && 'message' in error ? String(error.message) : String(error)
  if (platform !== 'win32') return raw
  const text = raw.replace(/^(?:SystemProxyCommandError|TunCommandError|Error):\s*/, '')
  const key = messages.get(text)
  if (key) return i18next.t(key)
  const status = /^Subscription returned HTTP (\d{3})$/.exec(text)
  if (status) return i18next.t('errors.http', { status: status[1] })
  const port = /^(?:Mixed port (\d+) is occupied|Mihomo is not listening on mixed port (\d+))/.exec(
    text
  )
  if (port) return i18next.t('mihomo.portUnavailable', { port: port[1] ?? port[2] })
  if (text.startsWith('PAC script failed conservative PAC validation'))
    return i18next.t('errors.pac')
  if (text.startsWith('Mihomo core is not running')) return i18next.t('errors.startCore')
  if (/^profile [\w-]+ does not exist$/.test(text)) return i18next.t('errors.changed')
  if (text.startsWith('failed to read profile ')) return i18next.t('errors.readProfile')
  if (/^failed to parse [\w-]+:|^[\w-]+ must contain a YAML object$/.test(text)) {
    const position = /at line (\d+) column (\d+)/.exec(text)
    return position
      ? i18next.t('errors.yamlPosition', { line: position[1], column: position[2] })
      : i18next.t('errors.yaml')
  }
  if (text.startsWith('Mihomo rejected ')) {
    // Preserve the safe, numbered diagnostic supplied by the core validator.
    const hint = text.match(/\)\. (.+)$/)?.[1]
    return [i18next.t('errors.config'), hint].filter(Boolean).join('\n')
  }
  return text
}
