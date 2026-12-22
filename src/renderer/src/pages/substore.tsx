import { Button } from '@heroui/react'
import BasePage from '@renderer/components/base/base-page'
import { useProfileConfig } from '@renderer/hooks/use-profile-config'
import { invokeCommand } from '@renderer/platform/tauri'
import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import { toast } from '@renderer/components/base/toast'

interface Session {
  url: string
  entries: { name: string; path: string }[]
}
export default function SubStore(): React.JSX.Element {
  const { t } = useTranslation()
  const { addProfileItem } = useProfileConfig()
  const [session, setSession] = useState<Session>()
  const [path, setPath] = useState('')
  const [busy, setBusy] = useState(false)
  const run = async (action: () => Promise<void>): Promise<void> => {
    setBusy(true)
    try {
      await action()
    } catch (e) {
      toast.error(String(e))
    } finally {
      setBusy(false)
    }
  }
  return (
    <BasePage
      title="Sub-Store"
      header={
        <div className="app-nodrag flex gap-2">
          <Button
            size="sm"
            isLoading={busy}
            onPress={() =>
              void run(async () => {
                setSession(await invokeCommand<Session>('open_substore'))
                setPath('')
              })
            }
          >
            {session ? t('common.refresh', 'Refresh') : t('common.start', 'Start')}
          </Button>
          {session && (
            <Button
              size="sm"
              isDisabled={busy}
              onPress={() =>
                void run(async () => {
                  await invokeCommand('stop_substore')
                  setSession(undefined)
                })
              }
            >
              {t('common.stop', 'Stop')}
            </Button>
          )}
        </div>
      }
    >
      {session ? (
        <div className="flex flex-col h-full gap-2">
          <div className="flex gap-2">
            <select
              className="flex-1 min-w-0 rounded-lg bg-default-100 px-2"
              aria-label="Sub-Store"
              value={path}
              onChange={(e) => setPath(e.target.value)}
            >
              <option value="">Sub-Store</option>
              {session.entries.map((item) => (
                <option key={item.path} value={item.path}>
                  {item.path}
                </option>
              ))}
            </select>
            <Button
              size="sm"
              color="primary"
              isDisabled={busy || !path}
              onPress={() =>
                void run(async () => {
                  const item = session.entries.find((entry) => entry.path === path)
                  if (!item) return
                  await addProfileItem({
                    type: 'remote',
                    name: item.name,
                    url: path,
                    substore: true
                  })
                  toast.success(t('common.success', 'Success'))
                })
              }
            >
              {t('common.import', 'Import')}
            </Button>
          </div>
          <iframe
            title="Sub-Store"
            className="w-full flex-1"
            sandbox="allow-scripts allow-same-origin allow-forms allow-downloads"
            referrerPolicy="no-referrer"
            src={session.url}
          />
        </div>
      ) : (
        <p className="p-4 text-default-500">
          {t(
            'extensions.substoreHint',
            'Start Sub-Store to manage subscriptions locally. Only run scripts you trust. Refresh the list after saving a subscription.'
          )}
        </p>
      )}
    </BasePage>
  )
}
