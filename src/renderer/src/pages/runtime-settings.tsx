import { errorMessage } from '@renderer/utils/error-message'
import { Button, Select, SelectItem, Switch, Input } from '@heroui/react'
import UpdaterModal, { type Release } from '@renderer/components/updater/updater-modal'
import { platform } from '@renderer/utils/init'
import { cardAvailable } from '@renderer/platform/features'
import { invokeCommand } from '@renderer/platform/tauri'
import Backup from '@renderer/components/settings/backup-transfer'
import BasePage from '@renderer/components/base/base-page'
import { useAppConfig } from '@renderer/hooks/use-app-config'
import { useState } from 'react'
import useSWR from 'swr'
import { useControledMihomoConfig } from '@renderer/hooks/use-controled-mihomo-config'
import { applyRuntimeSettings } from '@renderer/platform/runtime'
import { patchAppConfig as persist } from '@renderer/platform/config'
import { loginItem, setWindowShortcut, quitApp } from '@renderer/platform/desktop'
import { useTranslation } from 'react-i18next'
import { IoExitOutline } from 'react-icons/io5'
import { toast } from '@renderer/components/base/toast'

export default function RuntimeSettings(): React.JSX.Element {
  const { t } = useTranslation()
  const { appConfig, patchAppConfig } = useAppConfig()
  const { data: autoStart, mutate, isValidating, error } = useSWR('loginItem', () => loginItem())
  const [release, setRelease] = useState<Release | null>(null)
  const [checking, setChecking] = useState(false)
  const [pending, setPending] = useState(false)
  const { controledMihomoConfig: core } = useControledMihomoConfig()
  const [drafts, setDrafts] = useState<Record<string, string | undefined>>({})
  const inputProps = (key: string, saved: string) =>
    platform === 'win32'
      ? {
          value: drafts[key] ?? saved,
          onValueChange: (value: string) => setDrafts((prev) => ({ ...prev, [key]: value }))
        }
      : { defaultValue: saved }
  const finishEdit = (key: string): void => {
    if (platform === 'win32') setDrafts((prev) => ({ ...prev, [key]: undefined }))
  }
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
        <h2 className="font-semibold">{t('runtime.desktop', 'Desktop')}</h2>
        <Switch
          isDisabled={isValidating || autoStart === undefined || pending}
          isSelected={autoStart ?? false}
          onValueChange={(enabled) =>
            run(async () => {
              setPending(true)
              try {
                await mutate(await loginItem(enabled), false)
              } finally {
                setPending(false)
                void mutate()
              }
            })
          }
        >
          {t('settings.autoStart')}
        </Switch>
        {error && (
          <p role="alert" className="text-danger">
            {errorMessage(error)}
          </p>
        )}
        {(
          [
            ['widgetVisible', 'settings.showFloatingWindow', false],
            ['widgetPassthrough', 'runtime.passthrough', false],
            ['spinFloatingIcon', 'settings.spinFloatingIcon', true],
            ['disableAnimations', 'settings.disableAnimations', false],
            ['useSubStore', 'sider.cards.substore', true],
            ['enableTrafficLogger', 'settings.enableTrafficLogger', true],
            ['useHotReloadProfile', 'mihomo.hotReloadProfile.title', false],
            ['autoCloseConnection', 'mihomo.autoCloseConnection', true]
          ] as const
        )
          .filter(([key]) => key !== 'useSubStore' || cardAvailable('substore'))
          .map(([key, label, fallback]) => (
            <div key={key}>
              <Switch
                isSelected={appConfig?.[key] ?? fallback}
                onValueChange={(value) =>
                  run(async () => {
                    await patchAppConfig({ [key]: value })
                    if (key === 'useSubStore' && !value) await invokeCommand('stop_substore')
                  })
                }
              >
                {t(
                  label,
                  label === 'runtime.passthrough'
                    ? 'Pass clicks through the floating window'
                    : label
                )}
              </Switch>
            </div>
          ))}
        <Input
          key={appConfig?.showWindowShortcut}
          label={t('runtime.shortcut', 'Show window shortcut')}
          placeholder={platform === 'win32' ? 'Ctrl+Shift+K' : 'Command+Shift+K'}
          defaultValue={appConfig?.showWindowShortcut ?? ''}
          onBlur={(event) => {
            const previous = appConfig?.showWindowShortcut ?? ''
            const next = event.target.value.trim()
            if (next !== previous)
              run(async () => {
                await setWindowShortcut(next)
                try {
                  await persist({ showWindowShortcut: next })
                } catch (e) {
                  await setWindowShortcut(previous)
                  throw e
                }
              })
          }}
        />
        <h2 className="font-semibold">Mihomo</h2>
        {(['ipv6', 'unified-delay', 'tcp-concurrent'] as const).map((key) => (
          <div key={key}>
            <Switch
              isSelected={core?.[key] ?? false}
              onValueChange={(value) =>
                run(async () => {
                  await applyRuntimeSettings({ [key]: value })
                })
              }
            >
              {key}
            </Switch>
          </div>
        ))}
        <Select
          disallowEmptySelection
          label={t('runtime.logLevel', 'Log level')}
          selectedKeys={[core?.['log-level'] ?? 'info']}
          onChange={(event) => {
            const level = event.target.value as IMihomoConfig['log-level']
            run(async () => {
              await applyRuntimeSettings({ 'log-level': level })
            })
          }}
        >
          {['silent', 'error', 'warning', 'info', 'debug'].map((level) => (
            <SelectItem key={level}>{level}</SelectItem>
          ))}
        </Select>
        <Input
          label={t('runtime.testUrl', 'Delay test URL')}
          {...inputProps('delayTestUrl', appConfig?.delayTestUrl ?? '')}
          placeholder="https://www.gstatic.com/generate_204"
          onBlur={(e) => {
            const url = e.target.value.trim()
            finishEdit('delayTestUrl')
            if (platform === 'win32' && url) {
              let parsed: URL | undefined
              try {
                parsed = new URL(url)
              } catch {
                // The invalid draft is handled below without saving it.
              }
              if (!parsed || !/^https?:\/\//i.test(url) || parsed.username || parsed.password) {
                toast.error(t('errors.url'))
                return
              }
            }
            if (platform === 'win32' || !url || /^https?:\/\//.test(url))
              void patchAppConfig({ delayTestUrl: url })
            else toast.error('HTTP(S) URL')
          }}
        />
        {(['subscriptionTimeout', 'delayTestTimeout'] as const).map((key) => (
          <Input
            type="number"
            key={key}
            min={1000}
            max={60000}
            label={t('runtime.' + key, key) + ' (ms)'}
            {...inputProps(
              key,
              String(appConfig?.[key] ?? (key === 'subscriptionTimeout' ? 30000 : 5000))
            )}
            onBlur={(event) => {
              finishEdit(key)
              if (event.target.checkValidity() && event.target.value) {
                void patchAppConfig({ [key]: Number(event.target.value) })
              } else if (platform === 'win32') {
                toast.error(t('errors.timeoutRange'))
              }
            }}
          />
        ))}
        <div className="flex flex-wrap gap-2">
          <Button startContent={<IoExitOutline />} onPress={() => run(quitApp)}>
            {t('common.quit', 'Quit')}
          </Button>
        </div>
        {(platform === 'darwin' || platform === 'win32') && (
          <>
            <Switch
              isSelected={appConfig?.autoCheckUpdate ?? true}
              onValueChange={(value) => void patchAppConfig({ autoCheckUpdate: value })}
            >
              {t('settings.autoCheckUpdate')}
            </Switch>
            <p className="text-sm text-default-500">
              {platform === 'win32'
                ? t(
                    'windowsUpdate.hint',
                    'Check for a new Windows version every six hours. Builds without a release key can only open GitHub Releases.'
                  )
                : t(
                    'extensions.updateHint',
                    'Automatic checks require a build with a release key. Other builds can check GitHub manually.'
                  )}
            </p>
            <Button
              isLoading={checking}
              onPress={() =>
                run(async () => {
                  setChecking(true)
                  try {
                    const next = await invokeCommand<Release | null>('check_update', {
                      manual: true
                    })
                    if (next) setRelease(next)
                    else
                      toast.success(
                        platform === 'win32'
                          ? t('windowsUpdate.none', 'No newer Windows package is available.')
                          : t('actions.update.upToDate.title')
                      )
                  } finally {
                    setChecking(false)
                  }
                })
              }
            >
              {t('actions.update.button')}
            </Button>
            {release && <UpdaterModal {...release} onClose={() => setRelease(null)} />}
          </>
        )}
        <Backup />
      </section>
    </BasePage>
  )
}
