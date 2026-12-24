import { Card, CardBody, Chip, Switch } from '@heroui/react'
import React, { useId, useState } from 'react'
import { showErrorSync } from '@renderer/utils/error-display'
import { mihomoRulesDisable } from '@renderer/utils/ipc'
import { useTranslation } from 'react-i18next'

interface RuleItemProps extends IMihomoRulesDetail {
  index: number
  now: number
}

const RuleItem: React.FC<RuleItemProps> = (props) => {
  const { t } = useTranslation()
  const { type, payload, proxy, index: listIndex, extra } = props
  const ruleLabel = useId()
  const [pending, setPending] = useState(false)
  const isEnabled = !extra?.disabled

  const handleToggle = async (enabled: boolean): Promise<void> => {
    if (pending) return
    setPending(true)
    try {
      // rules-changed refreshes the authoritative state after a successful write.
      await mihomoRulesDisable({ [listIndex]: !enabled })
    } catch (error) {
      showErrorSync(error, t('rules.toggleFailed'))
    } finally {
      setPending(false)
    }
  }

  const formatRelativeTime = (timestamp: string): string => {
    const time = new Date(timestamp).getTime()
    if (time === 0) return t('rules.hitAt.never')
    const diff = Math.floor((props.now - time) / 1000)
    if (diff < 60) return t('rules.hitAt.seconds')
    if (diff < 3600) return t('rules.hitAt.minutes', { count: Math.floor(diff / 60) })
    if (diff < 86400) return t('rules.hitAt.hours', { count: Math.floor(diff / 3600) })
    return t('rules.hitAt.days', { count: Math.floor(diff / 86400) })
  }

  return (
    <div className={`w-full px-2 pb-2 ${listIndex === 0 ? 'pt-2' : ''}`}>
      <Card className={!isEnabled ? 'opacity-50' : ''}>
        <CardBody className="py-3 px-4">
          <div className="flex justify-between items-center gap-4">
            {/* 左侧：规则信息 */}
            <div className="flex-1 min-w-0 flex items-center gap-3">
              {/* 规则内容 */}
              <div id={ruleLabel} className="flex-1 min-w-0">
                <div title={payload} className="text-sm font-medium truncate mb-1.5">
                  {payload}
                </div>
                <div className="flex items-center gap-2">
                  <Chip size="sm" radius="sm" variant="bordered" className="text-xs">
                    {type}
                  </Chip>
                  <Chip size="sm" radius="sm" variant="bordered" className="text-xs">
                    {proxy}
                  </Chip>
                </div>
              </div>
            </div>

            {extra &&
              (() => {
                const total = extra.hitCount + extra.missCount
                const rate = total > 0 ? (extra.hitCount / total) * 100 : 0
                return (
                  <>
                    <div className="flex items-center gap-3 text-xs shrink-0">
                      <span className="text-foreground-500 whitespace-nowrap">
                        {formatRelativeTime(extra.hitAt || extra.missAt)}
                      </span>
                      <span className="text-foreground-600 font-medium whitespace-nowrap">
                        {extra.hitCount}/{total}
                      </span>
                      <Chip size="sm" variant="flat" color="primary" className="text-xs">
                        {rate.toFixed(1)}%
                      </Chip>
                    </div>
                    <Switch
                      size="sm"
                      isSelected={isEnabled}
                      isDisabled={pending}
                      onValueChange={handleToggle}
                      aria-labelledby={ruleLabel}
                    />
                  </>
                )
              })()}
          </div>
        </CardBody>
      </Card>
    </div>
  )
}

export default RuleItem
