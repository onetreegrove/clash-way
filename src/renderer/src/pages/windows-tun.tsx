import { Button, Switch } from '@heroui/react'
import BasePage from '@renderer/components/base/base-page'
import SettingCard from '@renderer/components/base/base-setting-card'
import SettingItem from '@renderer/components/base/base-setting-item'
import { useTunState } from '@renderer/hooks/use-tun-state'
import { manageWindowsTunService, setTunEnabled } from '@renderer/platform/tun'
import { showErrorSync } from '@renderer/utils/error-display'
import { useState } from 'react'
import { useTranslation } from 'react-i18next'

export default function WindowsTun(): React.JSX.Element {
  const { t } = useTranslation()
  const state = useTunState()
  const [managing, setManaging] = useState(false)
  const [busy, setBusy] = useState(false)
  const authorized = state?.authorizationState === 'authorized'
  const pending = busy || (state && state.transitionPhase !== 'idle')
  const manage = async (): Promise<void> => {
    setManaging(true)
    try {
      await manageWindowsTunService(!state?.serviceInstalled)
    } catch (error) {
      showErrorSync(error, t('tun.windows.service'))
    } finally {
      setManaging(false)
    }
  }
  const change = async (enable: boolean): Promise<void> => {
    setBusy(true)
    try {
      await setTunEnabled(enable)
    } catch (error) {
      showErrorSync(error, t('common.error.updateCoreConfigFailed'))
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
            isDisabled={!authorized || !!pending || managing}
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
            {state?.serviceInstalled ? t('tun.windows.remove') : t('tun.windows.install')}
          </Button>
        </SettingItem>
        <div className="space-y-2 text-sm text-default-600">
          {state?.serviceInstalled && <p>{t('tun.windows.ready')}</p>}
          {state?.desiredEnabled && !state.effectiveEnabled && !pending && (
            <p className="text-warning">{t('tun.windows.lost')}</p>
          )}
          {state && !authorized && <p className="text-warning">{t('tun.windows.admin')}</p>}
          {pending && <p role="status">{t('tun.windows.pending')}</p>}
          <p>{t('tun.windows.purpose')}</p>
          <p>{t('tun.windows.session')}</p>
        </div>
      </SettingCard>
    </BasePage>
  )
}
