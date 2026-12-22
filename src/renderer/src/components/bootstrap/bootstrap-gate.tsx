import { useEffect, useState, type ReactNode } from 'react'
import { getAppInfo } from '@renderer/platform/app-info'
import { applyAppInfo } from '@renderer/utils/init'
import { Button, Spinner } from '@heroui/react'
import { useTranslation } from 'react-i18next'

interface BootstrapGateProps {
  children: ReactNode
}

export default function BootstrapGate({ children }: BootstrapGateProps): ReactNode {
  const [ready, setReady] = useState(false)
  const [error, setError] = useState<string>()
  const [attempt, setAttempt] = useState(0)
  const { t } = useTranslation()

  useEffect(() => {
    let active = true

    void getAppInfo()
      .then((info) => {
        if (active) {
          applyAppInfo(info)
          setReady(true)
        }
      })
      .catch((error: unknown) => {
        if (active) setError(error instanceof Error ? error.message : String(error))
      })

    return () => {
      active = false
    }
  }, [attempt])

  return ready ? (
    children
  ) : (
    <main className="flex h-screen flex-col items-center justify-center gap-4 p-6">
      <h1 className="text-xl font-semibold">Clash Way</h1>
      {error ? (
        <>
          <p role="alert" className="max-w-xl break-words text-danger">
            {error}
          </p>
          <Button
            onPress={() => {
              setError(undefined)
              setAttempt((value) => value + 1)
            }}
          >
            {t('common.retry', 'Retry')}
          </Button>
        </>
      ) : (
        <Spinner aria-label={t('common.loading', 'Loading')} />
      )}
    </main>
  )
}
