import { ThemeProvider } from 'next-themes'
import { AppConfigProvider, useAppConfig } from '@renderer/hooks/use-app-config'
import FloatingApp from '@renderer/FloatingApp'
import { ToastProvider } from '../base/toast'

function FloatingRuntime(): React.JSX.Element {
  const { appConfig } = useAppConfig()
  return (
    <ThemeProvider
      key={appConfig?.appTheme ?? 'system'}
      attribute="class"
      defaultTheme={appConfig?.appTheme ?? 'system'}
    >
      <ToastProvider>
        <FloatingApp />
      </ToastProvider>
    </ThemeProvider>
  )
}

export default function FloatingBootstrap(): React.JSX.Element {
  return (
    <AppConfigProvider>
      <FloatingRuntime />
    </AppConfigProvider>
  )
}
