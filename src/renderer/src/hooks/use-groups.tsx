import React, { createContext, useContext, ReactNode } from 'react'
import useSWR, { KeyedMutator } from 'swr'
import { mihomoGroups } from '@renderer/platform/mihomo'
import { listenIpc } from '@renderer/utils/ipc'
import { manageListenerRegistration } from '@renderer/platform/tauri'

interface GroupsContextType {
  groups: IMihomoMixedGroup[] | undefined
  mutate: KeyedMutator<IMihomoMixedGroup[]>
}

const GroupsContext = createContext<GroupsContextType | undefined>(undefined)

export const GroupsProvider: React.FC<{ children: ReactNode }> = ({ children }) => {
  const { data: groups, mutate } = useSWR<IMihomoMixedGroup[]>('mihomoGroups', mihomoGroups, {
    errorRetryInterval: 200,
    errorRetryCount: 10,
    refreshInterval: 30000,
    dedupingInterval: 5000,
    revalidateOnFocus: false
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
      listenIpc<boolean | null>('mihomo://groups-changed', handler),
      'mihomo://groups-changed'
    )
  }, [mutate])

  return <GroupsContext.Provider value={{ groups, mutate }}>{children}</GroupsContext.Provider>
}

export const useGroups = (): GroupsContextType => {
  const context = useContext(GroupsContext)
  if (context === undefined) {
    throw new Error('useGroups must be used within an GroupsProvider')
  }
  return context
}
