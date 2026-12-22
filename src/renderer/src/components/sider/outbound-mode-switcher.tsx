import { Tabs, Tab } from '@heroui/react'
import { useAppConfig } from '@renderer/hooks/use-app-config'
import { useControledMihomoConfig } from '@renderer/hooks/use-controled-mihomo-config'
import { useGroups } from '@renderer/hooks/use-groups'
import { mihomoCloseAllConnections } from '@renderer/platform/mihomo'
import { setOutboundMode } from '@renderer/platform/core'
import { toast } from '@renderer/components/base/toast'
import { Key, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'

const OutboundModeSwitcher: React.FC = () => {
  const { t } = useTranslation()
  const { controledMihomoConfig, mutateControledMihomoConfig } = useControledMihomoConfig()
  const [pending, setPending] = useState(false)
  const changing = useRef(false)
  const { mutate: mutateGroups } = useGroups()
  const { appConfig } = useAppConfig()
  const { autoCloseConnection = true } = appConfig || {}
  const { mode } = controledMihomoConfig || {}

  const onChangeMode = async (mode: OutboundMode): Promise<void> => {
    if (changing.current || mode === controledMihomoConfig?.mode) return
    changing.current = true
    setPending(true)
    try {
      await setOutboundMode(mode)
      if (autoCloseConnection) {
        await mihomoCloseAllConnections().catch((error: unknown) => toast.warning(String(error)))
      }
    } catch (error) {
      toast.error(String(error))
    } finally {
      mutateControledMihomoConfig()
      void mutateGroups()
      changing.current = false
      setPending(false)
    }
  }
  if (!mode) return null
  return (
    <Tabs
      isDisabled={pending}
      fullWidth
      color="primary"
      selectedKey={mode}
      classNames={{
        tabList: 'bg-content1 shadow-medium outbound-mode-card'
      }}
      onSelectionChange={(key: Key) => onChangeMode(key as OutboundMode)}
    >
      <Tab
        className={`${mode === 'rule' ? 'font-bold' : ''}`}
        key="rule"
        title={t('sider.cards.outbound.rule')}
      />
      <Tab
        className={`${mode === 'global' ? 'font-bold' : ''}`}
        key="global"
        title={t('sider.cards.outbound.global')}
      />
      <Tab
        className={`${mode === 'direct' ? 'font-bold' : ''}`}
        key="direct"
        title={t('sider.cards.outbound.direct')}
      />
    </Tabs>
  )
}

export default OutboundModeSwitcher
