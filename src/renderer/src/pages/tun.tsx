import { Button, Input, Switch, Tab, Tabs } from '@heroui/react'
import BasePage from '@renderer/components/base/base-page'
import { showErrorSync } from '@renderer/utils/error-display'
import SettingCard from '@renderer/components/base/base-setting-card'
import SettingItem from '@renderer/components/base/base-setting-item'
import { useControledMihomoConfig } from '@renderer/hooks/use-controled-mihomo-config'
import {
  applyTunSettings,
  authorizeTunSession,
  type TunSettings,
  type TunStack
} from '@renderer/platform/tun'
import React, { Key, useMemo, useState } from 'react'
import { useAppConfig } from '@renderer/hooks/use-app-config'
import { MdDeleteForever } from 'react-icons/md'
import { useTunState } from '@renderer/hooks/use-tun-state'
import { toast } from '@renderer/components/base/toast'
import { useTranslation } from 'react-i18next'

const Tun: React.FC = () => {
  const { t } = useTranslation()
  const { controledMihomoConfig } = useControledMihomoConfig()
  const { appConfig, mutateAppConfig } = useAppConfig()
  const { autoSetDNS = true } = appConfig || {}
  const { tun } = controledMihomoConfig || {}
  const sourceValues = useMemo(
    () => ({
      device: tun?.device ?? 'utun1500',
      stack: (tun?.stack ?? 'mixed') as TunStack,
      autoRoute: tun?.['auto-route'] ?? true,
      autoRedirect: tun?.['auto-redirect'] ?? false,
      autoDetectInterface: tun?.['auto-detect-interface'] ?? true,
      dnsHijack: tun?.['dns-hijack'] ?? ['any:53'],
      strictRoute: tun?.['strict-route'] ?? false,
      routeExcludeAddress: tun?.['route-exclude-address'] ?? [],
      mtu: tun?.mtu ?? 1500
    }),
    [tun]
  )
  const [changed, setChanged] = useState(false)
  const [saving, setSaving] = useState(false)
  const [authPending, setAuthPending] = useState(false)
  const [draftValues, setDraftValues] = useState<typeof sourceValues | null>(null)
  const [dnsPending, setDnsPending] = useState(false)
  const actual = useTunState()
  const busy = authPending || saving || dnsPending || actual?.transitionPhase !== 'idle'
  const values = changed && draftValues ? draftValues : sourceValues
  const setValues = (v: typeof values): void => {
    setDraftValues(v)
    setChanged(true)
  }

  const handleExcludeAddressChange = (value: string, index: number): void => {
    const newExcludeAddresses = [...values.routeExcludeAddress]
    if (index === newExcludeAddresses.length) {
      if (value.trim() !== '') {
        newExcludeAddresses.push(value)
      }
    } else {
      if (value.trim() === '') {
        newExcludeAddresses.splice(index, 1)
      } else {
        newExcludeAddresses[index] = value
      }
    }
    setValues({ ...values, routeExcludeAddress: newExcludeAddresses })
  }

  const onSave = async (settings: TunSettings): Promise<void> => {
    setSaving(true)
    try {
      await applyTunSettings(settings)
      setChanged(false)
      setDraftValues(null)
    } catch (e) {
      showErrorSync(e, t('common.error.configSaveFailed'))
    } finally {
      setSaving(false)
    }
  }

  return (
    <>
      <BasePage
        title={t('tun.title')}
        header={
          changed && (
            <Button
              size="sm"
              className="app-nodrag"
              color="primary"
              isDisabled={busy}
              isLoading={saving}
              onPress={() =>
                onSave({
                  device: values.device,
                  stack: values.stack,
                  autoRoute: values.autoRoute,
                  autoRedirect: values.autoRedirect,
                  autoDetectInterface: values.autoDetectInterface,
                  dnsHijack: values.dnsHijack,
                  strictRoute: values.strictRoute,
                  routeExcludeAddress: values.routeExcludeAddress,
                  mtu: values.mtu
                })
              }
            >
              {t('common.save')}
            </Button>
          )
        }
      >
        <div className="p-3 text-sm" role="status">
          {actual ? (
            <>
              {actual.effectiveEnabled ? 'TUN ON' : 'TUN OFF'} · {actual.authorizationState} ·{' '}
              {actual.transitionPhase}
              {actual.lastError && (
                <p className="text-danger">
                  {actual.lastError.message} ({actual.lastError.rollbackStatus})
                </p>
              )}
            </>
          ) : (
            t('common.loading')
          )}
        </div>
        <SettingCard className="tun-settings">
          <SettingItem title={t('tun.core.title')} divider>
            <Button
              size="sm"
              color="primary"
              isDisabled={busy}
              isLoading={authPending}
              onPress={async () => {
                setAuthPending(true)
                try {
                  await authorizeTunSession()
                  toast.success(t('tun.notifications.coreAuthSuccess'))
                } catch (e) {
                  showErrorSync(e, t('common.error.coreAuthFailed'))
                } finally {
                  setAuthPending(false)
                }
              }}
            >
              {t('tun.core.auth')}
            </Button>
          </SettingItem>
          <SettingItem title={t('tun.dns.autoSet')} divider>
            <Switch
              size="sm"
              isSelected={autoSetDNS}
              isDisabled={busy}
              onValueChange={async (v) => {
                setDnsPending(true)
                try {
                  await applyTunSettings({ autoSetDNS: v })
                  await mutateAppConfig()
                } catch (e) {
                  showErrorSync(e, t('common.error.configSaveFailed'))
                } finally {
                  setDnsPending(false)
                }
              }}
            />
          </SettingItem>

          <SettingItem title={t('tun.stack.title')} divider>
            <Tabs
              size="sm"
              color="primary"
              selectedKey={values.stack}
              onSelectionChange={(key: Key) => setValues({ ...values, stack: key as TunStack })}
            >
              <Tab key="gvisor" title="gVisor" />
              <Tab key="mixed" title="Mixed" />
              <Tab key="system" title="System" />
            </Tabs>
          </SettingItem>
          <SettingItem title={t('tun.device.title')} divider>
            <Input
              size="sm"
              className="w-25"
              value={values.device}
              placeholder="utun1500"
              onValueChange={(v) => {
                setValues({ ...values, device: v })
              }}
            />
          </SettingItem>

          <SettingItem title={t('tun.strictRoute')} divider>
            <Switch
              size="sm"
              isSelected={values.strictRoute}
              onValueChange={(v) => {
                setValues({ ...values, strictRoute: v })
              }}
            />
          </SettingItem>
          <SettingItem title={t('tun.autoRoute')} divider>
            <Switch
              size="sm"
              isSelected={values.autoRoute}
              onValueChange={(v) => {
                setValues({ ...values, autoRoute: v })
              }}
            />
          </SettingItem>
          <SettingItem title={t('tun.autoDetectInterface')} divider>
            <Switch
              size="sm"
              isSelected={values.autoDetectInterface}
              onValueChange={(v) => {
                setValues({ ...values, autoDetectInterface: v })
              }}
            />
          </SettingItem>
          <SettingItem title="MTU" divider>
            <Input
              size="sm"
              type="number"
              className="w-25"
              value={values.mtu.toString()}
              onValueChange={(v) => {
                const num = parseInt(v)
                setValues({ ...values, mtu: isNaN(num) ? 1500 : num })
              }}
            />
          </SettingItem>
          <SettingItem title={t('tun.dnsHijack')} divider>
            <Input
              size="sm"
              className="w-[50%]"
              value={values.dnsHijack.join(',')}
              onValueChange={(v) => {
                const arr = v !== '' ? v.split(',') : []
                setValues({ ...values, dnsHijack: arr })
              }}
            />
          </SettingItem>
          <div className="flex flex-col items-stretch">
            <h3 className="mb-2">{t('tun.excludeAddress.title')}</h3>
            {[...values.routeExcludeAddress, ''].map((address, index) => (
              <div key={index} className="mb-2 flex">
                <Input
                  fullWidth
                  size="sm"
                  placeholder={t('tun.excludeAddress.placeholder')}
                  value={address}
                  onValueChange={(v) => handleExcludeAddressChange(v, index)}
                />
                {index < values.routeExcludeAddress.length && (
                  <Button
                    className="ml-2"
                    size="sm"
                    variant="flat"
                    color="warning"
                    onPress={() => handleExcludeAddressChange('', index)}
                  >
                    <MdDeleteForever className="text-lg" />
                  </Button>
                )}
              </div>
            ))}
          </div>
        </SettingCard>
      </BasePage>
    </>
  )
}

export default Tun
