import { Button, Input, Select, SelectItem } from '@heroui/react'
import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import { toast } from '@renderer/components/base/toast'
import { invokeCommand } from '@renderer/platform/tauri'

export default function Backup(): React.JSX.Element {
  const { t } = useTranslation()
  const [target, setTarget] = useState('local')
  const [location, setLocation] = useState('')
  const [user, setUser] = useState('')
  const [token, setToken] = useState('')
  const [password, setPassword] = useState('')
  const [busy, setBusy] = useState(false)
  const transfer = async (restore: boolean): Promise<void> => {
    if (
      restore &&
      !window.confirm(
        t(
          'extensions.restoreWarning',
          'Stop Mihomo and turn off the system proxy first. Restore replaces settings, profiles and overrides and quits the app. TUN, system proxy and script trust will be disabled. Continue?'
        )
      )
    )
      return
    if (
      !restore &&
      target !== 'local' &&
      location &&
      !window.confirm(t('extensions.overwrite', 'Replace the remote backup?'))
    )
      return
    setBusy(true)
    try {
      const result = await invokeCommand<string | null>('transfer_backup', {
        options: { target, location, user, token, password, restore }
      })
      if (result === null) return
      if (result) setLocation(result)
      toast.success(t('common.success', 'Success'))
    } catch (error) {
      toast.error(String(error))
    } finally {
      setBusy(false)
      setPassword('')
      setToken('')
    }
  }
  return (
    <fieldset disabled={busy} className="space-y-3">
      <legend className="font-semibold">
        {t('extensions.backup', 'Encrypted backup and restore')}
      </legend>
      <p className="text-sm text-default-500">
        {t(
          'extensions.scope',
          'Settings, profiles and overrides only. Keep your password safe. It cannot be recovered.'
        )}
      </p>
      <Select
        aria-label="Destination"
        selectedKeys={[target]}
        disallowEmptySelection
        onChange={(event) => {
          setTarget(event.target.value)
          setLocation('')
          setToken('')
          setUser('')
        }}
      >
        <SelectItem key="local">{t('extensions.local', 'Local file')}</SelectItem>
        <SelectItem key="webdav">WebDAV</SelectItem>
        <SelectItem key="gist">GitHub Gist</SelectItem>
      </Select>
      {target !== 'local' && (
        <>
          <Input
            label={
              target === 'gist'
                ? t('extensions.gist', 'Gist ID (leave blank to create a secret Gist)')
                : 'WebDAV HTTPS URL (…/clash-way.age)'
            }
            value={location}
            onValueChange={setLocation}
          />
          {target === 'webdav' && (
            <Input label={t('extensions.user', 'Username')} value={user} onValueChange={setUser} />
          )}
          <Input
            label={
              target === 'gist'
                ? 'GitHub Gist token'
                : t('extensions.davPassword', 'WebDAV password')
            }
            autoComplete="off"
            type="password"
            value={token}
            onValueChange={setToken}
          />
        </>
      )}
      <Input
        label={t('extensions.passphrase', 'Backup password (10+ characters)')}
        autoComplete="new-password"
        type="password"
        value={password}
        onValueChange={setPassword}
      />
      <div className="flex gap-2">
        <Button
          isDisabled={busy || password.length < 10}
          color="primary"
          onPress={() => void transfer(false)}
        >
          {t('extensions.export', 'Back up')}
        </Button>
        <Button
          isDisabled={busy || password.length < 10}
          color="warning"
          variant="flat"
          onPress={() => void transfer(true)}
        >
          {t('extensions.restore', 'Restore')}
        </Button>
      </div>
    </fieldset>
  )
}
