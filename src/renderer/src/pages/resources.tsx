import { Button, Spinner } from '@heroui/react'
import { useState } from 'react'
import useSWR from 'swr'
import BasePage from '@renderer/components/base/base-page'
import GeoData from '@renderer/components/resources/geo-data'
import { toast } from '@renderer/components/base/toast'
import { useCoreState } from '@renderer/hooks/use-core-state'
import { listProviders, updateResource, type ProviderKind } from '@renderer/platform/runtime'
import { useTranslation } from 'react-i18next'

function ProviderList({ kind }: { kind: ProviderKind }): React.JSX.Element {
  const { t } = useTranslation()
  const { data: core } = useCoreState()
  const { data, error, mutate, isLoading } = useSWR(
    core?.status === 'running' ? ['providers', kind] : null,
    () => listProviders(kind),
    { refreshInterval: 30000 }
  )
  const [pending, setPending] = useState<string>()
  const refresh = async (name: string): Promise<void> => {
    setPending(name)
    try {
      await updateResource(kind, name)
      await mutate()
    } catch (e) {
      toast.error(String(e))
    } finally {
      setPending(undefined)
    }
  }
  return (
    <section className="m-3 space-y-3 rounded-xl bg-content1 p-4">
      <h2 className="font-semibold">
        {kind === 'rules'
          ? t('runtime.ruleProviders', 'Rule providers')
          : t('runtime.proxyProviders', 'Proxy providers')}
      </h2>
      {isLoading && <Spinner size="sm" />}
      {core?.status !== 'running' && (
        <p>{t('runtime.stopped', 'Start Mihomo to view providers')}</p>
      )}
      {error && (
        <p role="alert" className="text-danger">
          {String(error)}{' '}
          <Button size="sm" onPress={() => void mutate()}>
            {t('common.retry', 'Retry')}
          </Button>
        </p>
      )}
      {data?.length === 0 && (
        <p className="text-sm text-default-500">{t('runtime.empty', 'No providers')}</p>
      )}
      {data?.map((row) => (
        <div key={row.name} className="flex items-center justify-between gap-2">
          <div className="min-w-0 break-all">
            {row.name} · {row.count ?? '—'}
            <div className="text-xs text-default-500">
              {row.vehicle} {row.updated && new Date(row.updated).toLocaleString()}
            </div>
          </div>
          {row.vehicle === 'HTTP' && (
            <Button
              size="sm"
              isLoading={pending === row.name}
              isDisabled={!!pending}
              onPress={() => void refresh(row.name)}
            >
              {t('common.update', 'Update')}
            </Button>
          )}
        </div>
      ))}
    </section>
  )
}

export default function Resources(): React.JSX.Element {
  const { t } = useTranslation()
  return (
    <BasePage title={t('sider.cards.resources')}>
      <ProviderList kind="proxies" />
      <ProviderList kind="rules" />
      <GeoData />
    </BasePage>
  )
}
