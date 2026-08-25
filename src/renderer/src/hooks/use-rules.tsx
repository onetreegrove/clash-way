import React, { createContext, useContext, ReactNode } from 'react'
import useSWR from 'swr'
import { mihomoRules } from '@renderer/platform/mihomo'
import { listenIpc } from '@renderer/utils/ipc'
import { manageListenerRegistration } from '@renderer/platform/tauri'

interface RulesContextType {
  rules: IMihomoRulesInfo | undefined
  mutate: () => void
}

const RulesContext = createContext<RulesContextType | undefined>(undefined)

export const RulesProvider: React.FC<{ children: ReactNode }> = ({ children }) => {
  const { data: rules, mutate } = useSWR<IMihomoRulesInfo>('mihomoRules', mihomoRules, {
    errorRetryInterval: 200,
    errorRetryCount: 10
  })

  React.useEffect(() => {
    const handler = (ready: boolean | null): void => {
      if (ready === null) {
        void mutate(undefined, false).catch(() => undefined)
      } else if (ready) {
        void mutate().catch(() => undefined)
      }
    }
    return manageListenerRegistration(
      listenIpc<boolean | null>('mihomo://rules-changed', handler),
      'mihomo://rules-changed'
    )
  }, [mutate])

  return <RulesContext.Provider value={{ rules, mutate }}>{children}</RulesContext.Provider>
}

export const useRules = (): RulesContextType => {
  const context = useContext(RulesContext)
  if (context === undefined) {
    throw new Error('useRules must be used within an RulesProvider')
  }
  return context
}
