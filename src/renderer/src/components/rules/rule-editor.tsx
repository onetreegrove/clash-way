import { Button, Textarea } from '@heroui/react'
import { useTranslation } from 'react-i18next'
import { useState } from 'react'
import { getOverrideConfig, setOverrideConfig } from '@renderer/platform/config'
import { ruleLines } from '@renderer/platform/runtime'
import { useProfileConfig } from '@renderer/hooks/use-profile-config'
import { useRules } from '@renderer/hooks/use-rules'
import { toast } from '../base/toast'

function ProfileRules({ id }: { id: string }): React.JSX.Element {
  const { t } = useTranslation()
  const { mutate } = useRules()
  const [base, setBase] = useState<IOverrideConfig>()
  const [pending, setPending] = useState(false)
  const [draft, setDraft] = useState({ prepend: '', append: '', delete: '' })
  const open = async (): Promise<void> => {
    setPending(true)
    try {
      const config = await getOverrideConfig()
      const rules = config.ruleSets?.[id]
      setDraft({
        prepend: rules?.prepend?.join('\n') ?? '',
        append: rules?.append?.join('\n') ?? '',
        delete: rules?.delete?.join('\n') ?? ''
      })
      setBase(config)
    } catch (e) {
      toast.error(String(e))
    } finally {
      setPending(false)
    }
  }
  const save = async (): Promise<void> => {
    if (!base) return
    setPending(true)
    try {
      const patch = {
        prepend: ruleLines(draft.prepend),
        append: ruleLines(draft.append),
        delete: ruleLines(draft.delete)
      }
      await setOverrideConfig({ ...base, ruleSets: { ...base.ruleSets, [id]: patch } })
      setBase(undefined)
      mutate()
      toast.success(t('runtime.saved', 'Saved'))
    } catch (e) {
      toast.error(String(e))
    } finally {
      setPending(false)
    }
  }
  if (!base)
    return (
      <Button size="sm" color="primary" isLoading={pending} onPress={() => void open()}>
        {t('runtime.editRules', 'Edit rules')}
      </Button>
    )
  return (
    <div className="space-y-2 p-2">
      <p className="text-xs text-default-500">
        {t(
          'runtime.ruleHint',
          'One rule per line. A numeric prefix sets the offset from the start or end. Deletions match entire rules.'
        )}
      </p>
      {(['prepend', 'append', 'delete'] as const).map((key) => (
        <Textarea
          key={key}
          label={t('runtime.' + key, key)}
          minRows={2}
          maxRows={4}
          placeholder="DOMAIN,example.org,DIRECT"
          value={draft[key]}
          onValueChange={(v) => setDraft({ ...draft, [key]: v })}
        />
      ))}
      <div className="flex gap-2">
        <Button size="sm" color="primary" isLoading={pending} onPress={() => void save()}>
          {t('common.save')}
        </Button>
        <Button size="sm" isDisabled={pending} onPress={() => setBase(undefined)}>
          {t('common.cancel')}
        </Button>
      </div>
    </div>
  )
}
export default function RuleEditor(): React.JSX.Element | null {
  const { profileConfig } = useProfileConfig()
  const id = profileConfig?.current
  return id ? <ProfileRules key={id} id={id} /> : null
}
