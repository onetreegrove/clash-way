import { Button, Spinner } from '@heroui/react'
import MihomoIcon from '@renderer/components/base/mihomo-icon'
import {
  getAppConfig,
  getControledMihomoConfig,
  getProfileConfig,
  getOverrideConfig
} from '@renderer/platform/config'
import {
  discoverLegacyData,
  getLegacyMigrationState,
  runLegacyMigration,
  skipLegacyMigration,
  type LegacyMigrationState
} from '@renderer/platform/migration'
import { platform } from '@renderer/utils/init'
import { invokeCommand } from '@renderer/platform/tauri'
import { recoverTunOnWebviewReady } from '@renderer/platform/tun'
import { lazy, Suspense, useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'

const MainRuntime = lazy(() => import('./main-runtime'))

function message(error: unknown): string {
  if (error instanceof Error) return error.message
  if (typeof error === 'string') {
    try {
      return JSON.parse(error).message ?? error
    } catch {
      return error
    }
  }
  return String(error)
}

export default function MainBootstrap(): React.JSX.Element {
  const { t } = useTranslation()
  const [ready, setReady] = useState(false)
  const [sources, setSources] = useState<string[]>([])
  const [migration, setMigration] = useState<LegacyMigrationState>()
  const [error, setError] = useState<string>()
  const [busy, setBusy] = useState(false)
  const [attempt, setAttempt] = useState(0)
  const [recoveryError, setRecoveryError] = useState<string>()

  useEffect(() => {
    let active = true
    void (async () => {
      const state = await getLegacyMigrationState()
      if (!active) return
      setMigration(state)
      if (state.status !== 'completed' && state.decision === 'pending') {
        const found = await discoverLegacyData()
        if (!active) return
        if (found.length || state.status === 'failed' || state.status === 'running') {
          setSources(state.source ? Array.from(new Set([state.source, ...found])) : found)
          if (state.errors?.length) setError(state.errors.map((error) => error.message).join('\n'))
          return
        }
      }
      await Promise.all([
        getAppConfig(),
        getControledMihomoConfig(),
        getProfileConfig(),
        getOverrideConfig()
      ])
      if (!active) return
      try {
        if (platform === 'win32') await invokeCommand('recover_windows_on_webview_ready')
        else await recoverTunOnWebviewReady()
      } catch (error) {
        if (active) setRecoveryError(message(error))
      }
      if (active) setReady(true)
    })().catch((error: unknown) => {
      if (active) setError(message(error))
    })
    return () => {
      active = false
    }
  }, [attempt])

  const decide = async (source?: string): Promise<void> => {
    setBusy(true)
    setError(undefined)
    try {
      const state = source ? await runLegacyMigration(source) : await skipLegacyMigration()
      setMigration(state)
      if (state.status === 'failed') {
        setError(
          state.errors?.map((error) => error.message).join('\n') ||
            t('startup.migrationFailed', 'Migration failed')
        )
      } else {
        setSources([])
        setAttempt((value) => value + 1)
      }
    } catch (error) {
      setError(message(error))
    } finally {
      setBusy(false)
    }
  }

  if (ready)
    return (
      <Suspense fallback={<Spinner />}>
        <MainRuntime recoveryError={recoveryError} />
      </Suspense>
    )
  return (
    <main className="flex min-h-screen flex-col items-center justify-center gap-4 p-6">
      <MihomoIcon className="h-16 w-16" />
      <h1 className="text-xl font-semibold">Clash Way</h1>
      {sources.length > 0 && (
        <>
          <h2>{t('startup.migration', 'Import existing configuration')}</h2>
          {sources.map((source) => (
            <Button
              key={source}
              className="h-auto max-w-full whitespace-normal py-3"
              isDisabled={busy}
              onPress={() => void decide(source)}
            >
              {source}
            </Button>
          ))}
          {migration?.status === 'not_started' && (
            <Button variant="light" isDisabled={busy} onPress={() => void decide()}>
              {t('startup.fresh', 'Start with a new configuration')}
            </Button>
          )}
        </>
      )}
      {error && (
        <>
          <p role="alert" className="max-w-xl whitespace-pre-wrap break-words text-danger">
            {error}
          </p>
          <Button
            isDisabled={busy}
            onPress={() => {
              setError(undefined)
              setAttempt((value) => value + 1)
            }}
          >
            {t('common.retry', 'Retry')}
          </Button>
        </>
      )}
      {((!error && !sources.length) || busy) && (
        <Spinner aria-label={t('common.loading', 'Loading')} />
      )}
    </main>
  )
}
