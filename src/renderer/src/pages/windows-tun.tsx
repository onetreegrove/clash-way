import { errorMessage } from '@renderer/utils/error-message'
import { Button, Input, Switch, Textarea } from '@heroui/react'
import BasePage from '@renderer/components/base/base-page'
import SettingCard from '@renderer/components/base/base-setting-card'
import SettingItem from '@renderer/components/base/base-setting-item'
import { useTunState } from '@renderer/hooks/use-tun-state'
import {
  applyWindowsTunSettings,
  manageWindowsTunService,
  repairWindowsTunSettings,
  setTunEnabled,
  type WindowsTunSettings,
  type TunStack
} from '@renderer/platform/tun'
import { useState } from 'react'
import { useTranslation } from 'react-i18next'

export default function WindowsTun(): React.JSX.Element {
  const { t } = useTranslation()
  const state = useTunState()
  const [managing, setManaging] = useState(false)
  // A newer TUN snapshot carries its own result, including changes made from the tray.
  const [failure, setFailure] = useState<{ snapshot: typeof state; message: string }>()
  const actionError = failure?.snapshot === state ? failure.message : undefined
  const [busy, setBusy] = useState(false)
  const authorized = state?.authorizationState === 'authorized'
  const pending = busy || (state && state.transitionPhase !== 'idle')
  const [draft, setDraft] = useState<WindowsTunSettings>()
  const settings = draft ?? state?.windowsSettings
  const disabled = !!pending || managing
  const repair = async (): Promise<void> => {
    setFailure(undefined)
    setBusy(true)
    try {
      await repairWindowsTunSettings()
      setDraft(undefined)
    } catch (error) {
      setFailure({ snapshot: state, message: errorMessage(error) })
    } finally {
      setBusy(false)
    }
  }
  const save = async (): Promise<void> => {
    if (!draft) return
    setFailure(undefined)
    setBusy(true)
    try {
      await applyWindowsTunSettings({
        ...draft,
        routeExcludeAddress: draft.routeExcludeAddress.map((line) => line.trim()).filter(Boolean)
      })
      setDraft(undefined)
    } catch (error) {
      setFailure({ snapshot: state, message: errorMessage(error) })
    } finally {
      setBusy(false)
    }
  }
  const manage = async (): Promise<void> => {
    setFailure(undefined)
    setManaging(true)
    try {
      await manageWindowsTunService(!state?.serviceInstalled || !!state?.serviceOutdated)
    } catch (error) {
      setFailure({ snapshot: state, message: errorMessage(error) })
    } finally {
      setManaging(false)
    }
  }
  const change = async (enable: boolean): Promise<void> => {
    setFailure(undefined)
    setBusy(true)
    try {
      await setTunEnabled(enable)
    } catch (error) {
      setFailure({ snapshot: state, message: errorMessage(error) })
    } finally {
      setBusy(false)
    }
  }

  return (
    <BasePage title={t('tun.title')}>
      <SettingCard>
        <SettingItem title="Windows TUN" divider>
          <Switch
            aria-label="Windows TUN"
            isSelected={state?.desiredEnabled ?? false}
            isDisabled={
              disabled || (!state?.desiredEnabled && (!authorized || !state?.windowsSettings))
            }
            onValueChange={change}
          />
        </SettingItem>
        <SettingItem title={t('tun.windows.service')} divider>
          <Button
            size="sm"
            variant="flat"
            color={state?.serviceInstalled ? 'default' : 'primary'}
            isLoading={managing}
            isDisabled={!state || !!pending || state?.desiredEnabled || managing}
            onPress={manage}
          >
            {state?.serviceOutdated
              ? t('tun.windows.upgrade')
              : state?.serviceInstalled
                ? t('tun.windows.remove')
                : t('tun.windows.install')}
          </Button>
        </SettingItem>
        <div className="space-y-2 text-sm text-default-600">
          {state?.serviceInstalled && !state.serviceOutdated && <p>{t('tun.windows.ready')}</p>}
          {(actionError || state?.lastError) && (
            <p role="alert" className="text-danger">
              {actionError || errorMessage(state?.lastError?.message ?? '')}
            </p>
          )}
          {state?.desiredEnabled && !state.effectiveEnabled && !pending && (
            <p className="text-warning">{t('tun.windows.lost')}</p>
          )}
          {state && !authorized && <p className="text-warning">{t('tun.windows.admin')}</p>}
          {pending && <p role="status">{t('tun.windows.pending')}</p>}
          <p>{t('tun.windows.purpose')}</p>
          <p>{t('tun.windows.session')}</p>
        </div>
      </SettingCard>
      {state?.windowsSettingsDamaged && (
        <SettingCard title={t('tun.windows.advanced')}>
          <p className="text-warning text-sm mb-3" role="alert">
            {t('tun.windows.damaged')}
          </p>
          <Button size="sm" color="primary" isDisabled={disabled} isLoading={busy} onPress={repair}>
            {t('tun.windows.repair')}
          </Button>
        </SettingCard>
      )}
      {state?.windowsSettings && settings && (
        <SettingCard title={t('tun.windows.advanced')}>
          <SettingItem title={t('tun.stack.title')} divider>
            <select
              aria-label={t('tun.stack.title')}
              className="bg-default-100 rounded-lg px-3"
              disabled={disabled}
              value={settings.stack}
              onChange={(e) => setDraft({ ...settings, stack: e.target.value as TunStack })}
            >
              <option value="mixed">Mixed</option>
              <option value="system">System</option>
              <option value="gvisor">gVisor</option>
            </select>
          </SettingItem>
          <SettingItem title="MTU (1280–9000)" divider>
            <Input
              size="sm"
              className="w-28"
              aria-label="MTU"
              type="number"
              min={1280}
              max={9000}
              isDisabled={disabled}
              value={settings.mtu ? String(settings.mtu) : ''}
              onValueChange={(value) => setDraft({ ...settings, mtu: Number(value) })}
            />
          </SettingItem>
          <SettingItem title={t('tun.strictRoute')} divider>
            <Switch
              aria-label={t('tun.strictRoute')}
              isDisabled={disabled}
              isSelected={settings.strictRoute}
              onValueChange={(strictRoute) => setDraft({ ...settings, strictRoute })}
            />
          </SettingItem>
          <SettingItem title={t('tun.dnsHijack')} divider>
            <Switch
              aria-label={t('tun.dnsHijack')}
              isDisabled={disabled}
              isSelected={settings.dnsHijack}
              onValueChange={(dnsHijack) => setDraft({ ...settings, dnsHijack })}
            />
          </SettingItem>
          <Textarea
            label={t('tun.windows.exclude')}
            placeholder="192.168.0.0/16"
            minRows={2}
            maxRows={5}
            isDisabled={disabled}
            value={settings.routeExcludeAddress.join('\n')}
            onValueChange={(value) =>
              setDraft({ ...settings, routeExcludeAddress: value.split('\n') })
            }
          />
          <div className="flex gap-2 justify-end mt-3">
            <Button
              size="sm"
              variant="light"
              isDisabled={!draft || disabled}
              onPress={() => setDraft(undefined)}
            >
              {t('common.cancel')}
            </Button>
            <Button
              size="sm"
              color="primary"
              isDisabled={
                !draft ||
                disabled ||
                !Number.isInteger(settings.mtu) ||
                settings.mtu < 1280 ||
                settings.mtu > 9000
              }
              onPress={save}
            >
              {t('common.save')}
            </Button>
          </div>
        </SettingCard>
      )}
    </BasePage>
  )
}
