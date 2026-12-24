import { useEffect } from 'react'
import { HashRouter } from 'react-router-dom'
import { ThemeProvider } from 'next-themes'
import App from '@renderer/App'
import BaseErrorBoundary from '../base/base-error-boundary'
import { ToastProvider, toast } from '../base/toast'
import { AppConfigProvider, useAppConfig } from '@renderer/hooks/use-app-config'
import { ControledMihomoConfigProvider } from '@renderer/hooks/use-controled-mihomo-config'
import { ProfileConfigProvider } from '@renderer/hooks/use-profile-config'
import { OverrideConfigProvider } from '@renderer/hooks/use-override-config'
import { GroupsProvider } from '@renderer/hooks/use-groups'
import { RulesProvider } from '@renderer/hooks/use-rules'
import {
  setWidgetPassthrough,
  showFloatingWindow,
  closeFloatingWindow,
  setWindowShortcut
} from '@renderer/platform/desktop'
import i18n from '@renderer/i18n'
import { platform } from '@renderer/utils/init'
import { manageListenerRegistration } from '@renderer/platform/tauri'
import { listenSystemProxyError } from '@renderer/platform/system-proxy'
import { showErrorSync } from '@renderer/utils/error-display'

function RuntimePreferences({ recoveryError }: { recoveryError?: string }): null {
  const { appConfig } = useAppConfig()
  const ready = !!appConfig
  useEffect(() => {
    if (platform !== 'win32') return
    // Background failures must also be visible when the proxy card is hidden.
    return manageListenerRegistration(
      listenSystemProxyError((error) =>
        showErrorSync(error.message, i18n.t('common.error.sysproxySetupFailed'))
      ),
      'system-proxy://error'
    )
  }, [])
  const {
    widgetVisible = false,
    widgetPassthrough = false,
    showWindowShortcut = ''
  } = appConfig ?? {}
  useEffect(() => {
    if (!ready) return
    void setWidgetPassthrough(widgetPassthrough).catch((e) => toast.error(String(e)))
  }, [ready, widgetPassthrough])
  useEffect(() => {
    if (!ready) return
    void (widgetVisible ? showFloatingWindow() : closeFloatingWindow()).catch((e) =>
      toast.error(String(e))
    )
  }, [ready, widgetVisible])
  useEffect(() => {
    if (!ready) return
    void setWindowShortcut(showWindowShortcut).catch((e) => toast.error(String(e)))
  }, [ready, showWindowShortcut])
  useEffect(() => {
    void i18n.changeLanguage(appConfig?.language ?? 'zh-CN')
  }, [appConfig?.language])
  useEffect(() => {
    if (recoveryError) toast.detailedError(recoveryError)
  }, [recoveryError])
  return null
}

export default function MainRuntime({
  recoveryError
}: {
  recoveryError?: string
}): React.JSX.Element {
  return (
    <ThemeProvider attribute="class" enableSystem defaultTheme="system">
      <BaseErrorBoundary>
        <HashRouter>
          <AppConfigProvider>
            <ControledMihomoConfigProvider>
              <ProfileConfigProvider>
                <OverrideConfigProvider>
                  <GroupsProvider>
                    <RulesProvider>
                      <ToastProvider>
                        <RuntimePreferences recoveryError={recoveryError} />
                        <App />
                      </ToastProvider>
                    </RulesProvider>
                  </GroupsProvider>
                </OverrideConfigProvider>
              </ProfileConfigProvider>
            </ControledMihomoConfigProvider>
          </AppConfigProvider>
        </HashRouter>
      </BaseErrorBoundary>
    </ThemeProvider>
  )
}
