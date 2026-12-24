import { errorMessage } from '@renderer/utils/error-message'
import { Button, Input, Select, SelectItem, Switch, Textarea } from '@heroui/react'
import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import BasePage from '@renderer/components/base/base-page'
import { toast } from '@renderer/components/base/toast'
import { useOverrideConfig } from '@renderer/hooks/use-override-config'
import { setOverrideConfig } from '@renderer/platform/config'
import { downloadOverride } from '@renderer/platform/runtime'

function createItem(): IOverrideItem {
  return {
    id: crypto.randomUUID(),
    type: 'local',
    name: '',
    ext: 'yaml',
    global: false,
    updated: Date.now(),
    file: "'+rules':\n  - DOMAIN,example.org,DIRECT"
  }
}

export default function OverrideEditor(): React.JSX.Element {
  const { t } = useTranslation()
  const { overrideConfig, mutateOverrideConfig } = useOverrideConfig()
  const [draft, setDraft] = useState<IOverrideItem>()
  const [pending, setPending] = useState(false)
  const [error, setError] = useState('')
  const items = overrideConfig?.items ?? []
  const save = async (updated: IOverrideItem[]): Promise<void> => {
    if (!overrideConfig || pending) return
    setPending(true)
    setError('')
    try {
      await setOverrideConfig({ ...overrideConfig, items: updated })
      setDraft(undefined)
      mutateOverrideConfig()
      toast.success(t('runtime.saved', 'Saved'))
    } catch (e) {
      setError(errorMessage(e))
    } finally {
      setPending(false)
    }
  }
  const download = async (): Promise<void> => {
    if (!draft?.url) return
    setPending(true)
    setError('')
    try {
      const file = await downloadOverride(draft.url)
      setDraft({ ...draft, type: 'remote', trusted: false, file })
    } catch (e) {
      setError(errorMessage(e))
    } finally {
      setPending(false)
    }
  }
  const move = (index: number, delta: number): void => {
    const next = items.slice()
    const [item] = next.splice(index, 1)
    next.splice(index + delta, 0, item)
    void save(next)
  }
  return (
    <BasePage title={t('sider.cards.override', 'Overrides')}>
      <section className="p-4 space-y-3">
        <p className="text-sm text-default-500">
          {t(
            'runtime.order',
            'Global overrides run first. Link other overrides in profile settings. Use +rules, rules+ and key! to prepend, append or replace.'
          )}
        </p>
        {error && (
          <p role="alert" className="break-words text-danger">
            {error}
          </p>
        )}
        {draft ? (
          <fieldset disabled={pending} className="space-y-3">
            <div className="flex gap-2">
              <Input
                label={t('common.name', 'Name')}
                value={draft.name}
                onValueChange={(name) => setDraft({ ...draft, name })}
              />
              <Select
                className="max-w-40"
                disallowEmptySelection
                selectedKeys={[draft.ext]}
                label={t('common.type', 'Type')}
                onChange={(e) =>
                  setDraft({
                    ...draft,
                    ext: e.target.value as IOverrideItem['ext'],
                    trusted: false
                  })
                }
              >
                <SelectItem key="yaml">YAML</SelectItem>
                <SelectItem key="js">JavaScript</SelectItem>
              </Select>
            </div>
            <div className="flex gap-2 items-center">
              <Input
                label="URL"
                placeholder="https://"
                value={draft.url ?? ''}
                onValueChange={(url) => setDraft({ ...draft, url })}
              />
              <Button size="sm" isDisabled={!draft.url || pending} onPress={() => void download()}>
                {t('runtime.fetch', 'Load preview')}
              </Button>
            </div>
            <Textarea
              label={draft.ext === 'js' ? 'function main(profile) { return profile }' : 'YAML'}
              minRows={9}
              maxRows={20}
              classNames={{ input: 'font-mono text-xs' }}
              value={draft.file ?? ''}
              onValueChange={(file) => setDraft({ ...draft, file, trusted: false })}
            />
            <Switch
              isSelected={!!draft.global}
              onValueChange={(global) => setDraft({ ...draft, global })}
            >
              {t('profiles.editInfo.override.global')}
            </Switch>
            {draft.ext === 'js' && (
              <div>
                <Switch
                  color="warning"
                  isSelected={!!draft.trusted}
                  onValueChange={(trusted) => setDraft({ ...draft, trusted })}
                >
                  {t('runtime.trust', 'Allow this script to read and modify profile data')}
                </Switch>
              </div>
            )}
            <div className="flex gap-2">
              <Button
                color="primary"
                isLoading={pending}
                isDisabled={!draft.name.trim() || !draft.file?.trim()}
                onPress={() => {
                  const item = { ...draft, loadError: undefined, updated: Date.now() }
                  void save(
                    items.some((i) => i.id === item.id)
                      ? items.map((i) => (i.id === item.id ? item : i))
                      : [...items, item]
                  )
                }}
              >
                {t('common.save')}
              </Button>
              <Button
                onPress={() => {
                  setDraft(undefined)
                  setError('')
                }}
              >
                {t('common.cancel')}
              </Button>
            </div>
          </fieldset>
        ) : (
          <>
            <Button
              size="sm"
              color="primary"
              isDisabled={!overrideConfig || pending}
              onPress={() => setDraft(createItem())}
            >
              ＋ {t('common.add', 'Add')}
            </Button>
            {items.map((item, index) => (
              <div key={item.id} className="flex gap-2 items-center bg-content1 rounded-xl p-3">
                <div className="flex-1 min-w-0 break-words">
                  {item.name}
                  <p className="text-xs text-default-500">
                    {item.ext} ·{' '}
                    {item.global
                      ? t('profiles.editInfo.override.global')
                      : t('sider.cards.profiles')}{' '}
                    {item.ext === 'js' && !item.trusted ? ' · OFF' : ''}
                  </p>
                  {item.loadError && <p className="text-danger">{item.loadError}</p>}
                </div>
                <Button
                  size="sm"
                  isIconOnly
                  isDisabled={pending || index === 0}
                  onPress={() => move(index, -1)}
                >
                  ↑
                </Button>
                <Button
                  size="sm"
                  isIconOnly
                  isDisabled={pending || index === items.length - 1}
                  onPress={() => move(index, 1)}
                >
                  ↓
                </Button>
                <Button size="sm" isDisabled={pending} onPress={() => setDraft(item)}>
                  {t('common.edit', 'Edit')}
                </Button>
                <Button
                  size="sm"
                  color="danger"
                  variant="light"
                  isDisabled={pending}
                  onPress={() => {
                    if (
                      window.confirm(
                        t('runtime.remove', { name: item.name, defaultValue: 'Delete {{name}}?' })
                      )
                    )
                      void save(items.filter((i) => i.id !== item.id))
                  }}
                >
                  {t('common.delete', 'Delete')}
                </Button>
              </div>
            ))}
          </>
        )}
      </section>
    </BasePage>
  )
}
