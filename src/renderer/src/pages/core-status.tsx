import { Button, Chip } from '@heroui/react'
import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import { IoPlay, IoStop, IoRefresh } from 'react-icons/io5'
import BasePage from '@renderer/components/base/base-page'
import { useCoreState } from '@renderer/hooks/use-core-state'
import { startCore, stopCore, restartCore, type CoreSnapshot } from '@renderer/platform/core'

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
      setError(error instanceof Error ? error.message : String(error))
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
        {(error || core?.last_error) && (
          <p role="alert" className="whitespace-pre-wrap break-words text-danger">
            {error || core?.last_error}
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
