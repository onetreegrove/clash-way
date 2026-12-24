import BasePage from '@renderer/components/base/base-page'
import RuleItem from '@renderer/components/rules/rule-item'
import { Virtuoso } from 'react-virtuoso'
import { useEffect, useMemo, useState } from 'react'
import { Divider, Input } from '@heroui/react'
import { useRules } from '@renderer/hooks/use-rules'
import { includesIgnoreCase } from '@renderer/utils/includes'
import { useTranslation } from 'react-i18next'

import RuleEditor from '@renderer/components/rules/rule-editor'
const RULES_FILTER_KEY = 'rules-filter'

const Rules: React.FC = () => {
  const { rules } = useRules()
  const [filter, setFilter] = useState(() => localStorage.getItem(RULES_FILTER_KEY) || '')
  const { t } = useTranslation()
  const [now, setNow] = useState(Date.now)

  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 30_000)
    return () => clearInterval(timer)
  }, [])

  useEffect(() => {
    localStorage.setItem(RULES_FILTER_KEY, filter)
  }, [filter])

  const filteredRules = useMemo(() => {
    if (!rules) return []
    const indexed = rules.rules.map((rule, index) =>
      rule.index == null ? { ...rule, index } : rule
    )
    if (filter === '') return indexed
    return indexed.filter((rule) => {
      return (
        includesIgnoreCase(rule.payload, filter) ||
        includesIgnoreCase(rule.type, filter) ||
        includesIgnoreCase(rule.proxy, filter)
      )
    })
  }, [rules, filter])

  return (
    <BasePage title={t('rules.title')}>
      <div className="sticky top-0 z-40">
        <div className="px-2">
          <RuleEditor />
        </div>
        <div className="flex p-2">
          <Input
            size="sm"
            value={filter}
            placeholder={t('rules.filter')}
            isClearable
            onValueChange={setFilter}
          />
        </div>
        <Divider />
      </div>
      <div className="h-[calc(100vh-136px)] mt-px">
        <Virtuoso
          data={filteredRules}
          computeItemKey={(_, rule) => rule.index}
          itemContent={(_, rule) => <RuleItem now={now} {...rule} />}
        />
      </div>
    </BasePage>
  )
}

export default Rules
