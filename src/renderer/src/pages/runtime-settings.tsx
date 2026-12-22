import { Button, Select, SelectItem, Switch } from '@heroui/react'
import BasePage from '@renderer/components/base/base-page'
import { useAppConfig } from '@renderer/hooks/use-app-config'
import { showFloatingWindow, closeFloatingWindow, quitApp } from '@renderer/platform/desktop'
import { useTranslation } from 'react-i18next'
import { IoOpenOutline, IoCloseOutline, IoExitOutline } from 'react-icons/io5'
import { toast } from '@renderer/components/base/toast'

export default function RuntimeSettings(): React.JSX.Element {
  const { t } = useTranslation()
  const { appConfig, patchAppConfig } = useAppConfig()
  const run = (action: () => Promise<void>): void => {
    void action().catch((error: unknown) => toast.error(String(error)))
  }
  return (
    <BasePage title={t('settings.title')}>
      <section className="max-w-2xl space-y-5 p-4">
        <Select
          label={t('settings.language')}
          selectedKeys={[appConfig?.language ?? 'zh-CN']}
          onChange={(event) =>
            void patchAppConfig({ language: event.target.value as IAppConfig['language'] })
          }
        >
          <SelectItem key="zh-CN">简体中文</SelectItem>
          <SelectItem key="zh-TW">繁體中文</SelectItem>
          <SelectItem key="en-US">English</SelectItem>
          <SelectItem key="ru-RU">Русский</SelectItem>
          <SelectItem key="fa-IR">فارسی</SelectItem>
        </Select>
        <Select
          label={t('settings.theme', 'Appearance')}
          selectedKeys={[appConfig?.appTheme ?? 'system']}
          onChange={(event) =>
            void patchAppConfig({ appTheme: event.target.value as IAppConfig['appTheme'] })
          }
        >
          <SelectItem key="system">{t('settings.theme.system', 'System')}</SelectItem>
          <SelectItem key="light">{t('settings.theme.light', 'Light')}</SelectItem>
          <SelectItem key="dark">{t('settings.theme.dark', 'Dark')}</SelectItem>
        </Select>
        <Switch
          isSelected={appConfig?.enableTrafficLogger ?? true}
          onValueChange={(enabled) => void patchAppConfig({ enableTrafficLogger: enabled })}
        >
          {t('settings.enableTrafficLogger', 'Traffic history')}
        </Switch>
        <div className="flex flex-wrap gap-2">
          <Button startContent={<IoOpenOutline />} onPress={() => run(showFloatingWindow)}>
            {t('settings.showFloating', 'Show floating window')}
          </Button>
          <Button startContent={<IoCloseOutline />} onPress={() => run(closeFloatingWindow)}>
            {t('settings.hideFloating', 'Hide floating window')}
          </Button>
          <Button startContent={<IoExitOutline />} onPress={() => run(quitApp)}>
            {t('common.quit', 'Quit')}
          </Button>
        </div>
      </section>
    </BasePage>
  )
}
