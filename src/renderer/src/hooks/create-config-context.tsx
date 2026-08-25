import React, { createContext, useContext, ReactNode, useEffect } from 'react'
import { listenIpc } from '@renderer/utils/ipc'
import useSWR, { KeyedMutator } from 'swr'
import { manageListenerRegistration } from '@renderer/platform/tauri'

interface ConfigContextValue<T> {
  config: T | undefined
  mutate: KeyedMutator<T>
}

interface CreateConfigContextOptions<T> {
  swrKey: string
  fetcher: () => Promise<T>
  ipcEvent: string
}

export function createConfigContext<T>(options: CreateConfigContextOptions<T>) {
  const { swrKey, fetcher, ipcEvent } = options
  const Context = createContext<ConfigContextValue<T> | undefined>(undefined)

  const Provider: React.FC<{ children: ReactNode }> = ({ children }) => {
    const { data: config, mutate } = useSWR(swrKey, fetcher)

    useEffect(() => {
      const handler = (): void => {
        mutate()
      }
      return manageListenerRegistration(listenIpc(ipcEvent, handler), ipcEvent)
    }, [mutate])

    return <Context.Provider value={{ config, mutate }}>{children}</Context.Provider>
  }

  const useConfig = (): ConfigContextValue<T> => {
    const context = useContext(Context)
    if (!context) {
      throw new Error(`useConfig must be used within Provider`)
    }
    return context
  }

  return { Provider, useConfig, Context }
}
