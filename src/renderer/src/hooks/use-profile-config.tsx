import React, { ReactNode, useCallback, useRef } from 'react'
import { useTranslation } from 'react-i18next'
import { showError } from '@renderer/utils/error-display'
import { getProfileConfig, setProfileConfig as set } from '@renderer/platform/config'
import {
  addProfileItem as add,
  changeCurrentProfile as change,
  removeProfileItem as remove,
  updateProfileItem as update
} from '@renderer/platform/profiles'
import { scheduleProfiles } from '@renderer/platform/profile-scheduler'
import { toast } from '@renderer/components/base/toast'
import { emitIpc } from '@renderer/utils/ipc'
import { createConfigContext } from './create-config-context'

const { Provider, useConfig } = createConfigContext<IProfileConfig>({
  swrKey: 'getProfileConfig',
  fetcher: getProfileConfig,
  ipcEvent: 'config://profiles-changed'
})

interface ProfileConfigContextType {
  profileConfig: IProfileConfig | undefined
  setProfileConfig: (config: IProfileConfig) => Promise<void>
  mutateProfileConfig: () => void
  addProfileItem: (item: Partial<IProfileItem>) => Promise<void>
  updateProfileItem: (item: IProfileItem, expected: IProfileItem) => Promise<void>
  removeProfileItem: (id: string, confirmLast: boolean) => Promise<void>
  changeCurrentProfile: (id: string) => Promise<void>
}

const ProfileConfigContext = React.createContext<ProfileConfigContextType | undefined>(undefined)

export const ProfileConfigProvider: React.FC<{ children: ReactNode }> = ({ children }) => {
  return (
    <Provider>
      <ProfileConfigContextWrapper>{children}</ProfileConfigContextWrapper>
    </Provider>
  )
}

const ProfileConfigContextWrapper: React.FC<{ children: ReactNode }> = ({ children }) => {
  const { config, mutate } = useConfig()
  const { t } = useTranslation()
  const targetProfileId = useRef<string | null>(null)
  const pendingTask = useRef<Promise<void> | null>(null)

  React.useEffect(() => scheduleProfiles(config?.items ?? [], toast.error), [config?.items])

  const withErrorHandling = useCallback(
    (action: () => Promise<void>, errorKey: string, updateTray = true) =>
      async () => {
        try {
          await action()
        } catch (e) {
          await showError(String(e) === 'profileChanged' ? t('profiles.changed') : e, t(errorKey))
          throw e
        } finally {
          mutate()
          if (updateTray) {
            void emitIpc('desktop://tray-refresh', undefined)
          }
        }
      },
    [mutate, t]
  )

  const setProfileConfig = useCallback(
    (cfg: IProfileConfig) =>
      withErrorHandling(async () => {
        await mutate(await set(cfg), false)
      }, 'common.error.saveProfileConfigFailed')(),
    [mutate, withErrorHandling]
  )

  const addProfileItem = useCallback(
    (item: Partial<IProfileItem>) =>
      withErrorHandling(async () => {
        await add(item)
      }, 'common.error.addProfileFailed')(),
    [withErrorHandling]
  )

  const removeProfileItem = useCallback(
    (id: string, confirmLast: boolean) =>
      withErrorHandling(async () => {
        await remove(id, confirmLast)
      }, 'common.error.deleteProfileFailed')(),
    [withErrorHandling]
  )

  const updateProfileItem = useCallback(
    (item: IProfileItem, expected: IProfileItem) =>
      withErrorHandling(async () => {
        await update(item, expected)
      }, 'common.error.updateProfileFailed')(),
    [withErrorHandling]
  )

  const processChange = useCallback(async () => {
    if (pendingTask.current) return

    while (targetProfileId.current) {
      const targetId = targetProfileId.current
      targetProfileId.current = null

      pendingTask.current = change(targetId).then((committed) => {
        void mutate(committed, false)
        void emitIpc('desktop://tray-refresh', undefined)
      })
      try {
        await pendingTask.current
      } catch (e) {
        const errorMsg = (e as { message?: string })?.message || String(e)
        if (errorMsg.includes('reply was never sent')) {
          setTimeout(() => mutate(), 1000)
        } else {
          await showError(errorMsg, t('common.error.switchProfileFailed'))
          mutate()
        }
      } finally {
        pendingTask.current = null
      }
    }
  }, [mutate, t])

  const changeCurrentProfile = useCallback(
    async (id: string) => {
      if (targetProfileId.current === id) return

      targetProfileId.current = id
      await processChange()
    },
    [processChange]
  )

  React.useEffect(() => {
    return () => {
      targetProfileId.current = null
    }
  }, [])

  return (
    <ProfileConfigContext.Provider
      value={{
        profileConfig: config,
        setProfileConfig,
        mutateProfileConfig: mutate,
        addProfileItem,
        removeProfileItem,
        updateProfileItem,
        changeCurrentProfile
      }}
    >
      {children}
    </ProfileConfigContext.Provider>
  )
}

export const useProfileConfig = (): ProfileConfigContextType => {
  const context = React.useContext(ProfileConfigContext)
  if (!context) {
    throw new Error('useProfileConfig must be used within a ProfileConfigProvider')
  }
  return context
}
