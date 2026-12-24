import { errorMessage } from '@renderer/utils/error-message'
import { Button, Chip, Input } from '@heroui/react'
import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import { IoPlay, IoStop, IoRefresh } from 'react-icons/io5'
import BasePage from '@renderer/components/base/base-page'
import { useControledMihomoConfig } from '@renderer/hooks/use-controled-mihomo-config'
import { useSystemProxyState } from '@renderer/hooks/use-system-proxy-state'
import { useTunState } from '@renderer/hooks/use-tun-state'
import { applyRuntimeSettings } from '@renderer/platform/runtime'
import { platform } from '@renderer/utils/init'
import { useCoreState } from '@renderer/hooks/use-core-state'
import { startCore, stopCore, restartCore, type CoreSnapshot } from '@renderer/platform/core'

function WindowsMixedPort({
  pending,
  setPending
}: {
  pending: boolean
  setPending: (busy: boolean) => void
}): React.JSX.Element {
  const { t } = useTranslation()
  const { controledMihomoConfig } = useControledMihomoConfig()
  const current = controledMihomoConfig?.['mixed-port']
  const proxy = useSystemProxyState()
  const tun = useTunState()
  const locked = proxy?.enabled || proxy?.recovering || tun?.desiredEnabled
  const [draft, setDraft] = useState<string>()
  const [error, setError] = useState<string>()
  const value = draft ?? (current ? String(current) : '')
  const port = Number(value)
  const valid = /^[0-9]{1,5}$/.test(value) && port > 0 && port <= 65535
  const save = async (): Promise<void> => {
    if (pending || locked || !valid || current === port) return
    setPending(true)
    setError(undefined)
    try {
      await applyRuntimeSettings({ 'mixed-port': port })
      setDraft(undefined)
    } catch (e) {
      const message = e instanceof Error ? e.message : String(e)
      setError(
        message === 'mixedPortUnavailable'
          ? t('mihomo.portUnavailable', { port })
          : errorMessage(message)
      )
    } finally {
      setPending(false)
    }
  }
  return (
    <div className="space-y-2">
      <div className="flex items-center gap-3">
        <Input
          className="max-w-60"
          size="sm"
          label={t('mihomo.mixedPort')}
          inputMode="numeric"
          placeholder="1–65535"
          value={value}
          isDisabled={pending || current === undefined}
          isInvalid={draft !== undefined && !valid}
          onValueChange={(text) => {
            setDraft(text)
            setError(undefined)
          }}
        />
        <Button
          color="primary"
          size="sm"
          isDisabled={!!locked || pending || !valid || current === port || current === undefined}
          onPress={save}
        >
          {t('common.save')}
        </Button>
      </div>
      <p className="text-sm text-default-500">
        {locked ? t('mihomo.portLocked') : t('mihomo.portHint')}
      </p>
      {error && (
        <p role="alert" className="text-sm text-danger">
          {error}
        </p>
      )}
    </div>
  )
}

export default function CoreStatusPage(): React.JSX.Element {
  const { t } = useTranslation()
  const { data: core, mutate } = useCoreState()
  const [pending, setPending] = useState(false)
  const [error, setError] = useState<string>()
  const act = async (action: () => Promise<CoreSnapshot>): Promise<void> => {
    setPending(true)
    setError(undefined)
    try {
      await mutate(await action(), false)
    } catch (error) {
      setError(errorMessage(error))
    } finally {
      setPending(false)
      void mutate()
    }
  }
  return (
    <BasePage title={t('mihomo.title')}>
      <section className="space-y-4 p-4">
        <div className="flex items-center gap-3">
          <h2 className="text-lg font-semibold">Mihomo</h2>
          <Chip color={core?.status === 'running' ? 'success' : 'default'}>
            {core?.status ?? t('common.loading', 'Loading')}
          </Chip>
        </div>
        <div className="flex gap-2">
          <Button
            startContent={<IoPlay />}
            isDisabled={pending || core?.status === 'running'}
            onPress={() => void act(startCore)}
          >
            {t('common.start', 'Start')}
          </Button>
          <Button
            startContent={<IoStop />}
            isDisabled={pending || core?.status === 'stopped'}
            onPress={() => void act(stopCore)}
          >
            {t('common.stop', 'Stop')}
          </Button>
          <Button
            startContent={<IoRefresh />}
            isLoading={pending}
            isDisabled={pending}
            onPress={() => void act(restartCore)}
          >
            {t('mihomo.restart')}
          </Button>
        </div>
        {platform === 'win32' && <WindowsMixedPort pending={pending} setPending={setPending} />}
        {(error || core?.last_error) && (
          <p role="alert" className="whitespace-pre-wrap break-words text-danger">
            {error || errorMessage(core?.last_error ?? '')}
          </p>
        )}
        <dl className="space-y-2 text-sm">
          <dt>{t('startup.configPath', 'Runtime configuration')}</dt>
          <dd className="break-all text-foreground-500">{core?.runtime_config_path}</dd>
        </dl>
      </section>
    </BasePage>
  )
}
