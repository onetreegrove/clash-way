import { Switch } from '@heroui/react'
import BasePage from '@renderer/components/base/base-page'
import SettingCard from '@renderer/components/base/base-setting-card'
import SettingItem from '@renderer/components/base/base-setting-item'
import { useTunState } from '@renderer/hooks/use-tun-state'
import { setTunEnabled } from '@renderer/platform/tun'
import { showErrorSync } from '@renderer/utils/error-display'
import { useState } from 'react'
import { useTranslation } from 'react-i18next'

export default function WindowsTun(): React.JSX.Element {
  const { t } = useTranslation()
  const state = useTunState()
  const [busy, setBusy] = useState(false)
  const authorized = state?.authorizationState === 'authorized'
  const pending = busy || (state && state.transitionPhase !== 'idle')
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
            isSelected={state?.effectiveEnabled ?? false}
            isDisabled={!authorized || !!pending}
            onValueChange={change}
          />
        </SettingItem>
        <div className="space-y-2 text-sm text-default-600">
          {state && !authorized && <p className="text-warning">{t('tun.windows.admin')}</p>}
          {pending && <p role="status">{t('tun.windows.pending')}</p>}
          <p>{t('tun.windows.purpose')}</p>
          <p>{t('tun.windows.session')}</p>
        </div>
      </SettingCard>
    </BasePage>
  )
}
