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
import i18n from '@renderer/i18n'

function RuntimePreferences({ recoveryError }: { recoveryError?: string }): null {
  const { appConfig } = useAppConfig()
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
