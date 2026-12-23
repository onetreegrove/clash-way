import { Button } from '@heroui/react'
import { useAppConfig } from '@renderer/hooks/use-app-config'
import { invokeCommand } from '@renderer/platform/tauri'
import React, { useState } from 'react'
import useSWR from 'swr'
import { platform } from '@renderer/utils/init'
import { MdNewReleases } from 'react-icons/md'
import UpdaterModal from './updater-modal'
import type { Release } from './updater-modal'

interface Props {
  iconOnly?: boolean
  children?: React.ReactNode
}

const UpdaterButton: React.FC<Props> = (props) => {
  const { appConfig } = useAppConfig()
  const { iconOnly } = props
  const { autoCheckUpdate, useWindowFrame = false } = appConfig || {}
  const [openModal, setOpenModal] = useState(false)
  const { data: latest } = useSWR(
    (autoCheckUpdate ?? (platform === 'win32' && !!appConfig)) ? 'checkUpdate' : null,
    () => {
      const check = invokeCommand<Release | null>('check_update', { manual: false })
      // SWR pauses polling on a cached error. Keep the next scheduled Windows
      // check after a transient outage. Manual checks still report the error.
      return platform === 'win32' ? check.catch(() => null) : check
    },
    {
      refreshInterval: 1000 * 60 * 60 * 6,
      revalidateOnFocus: false,
      refreshWhenHidden: platform === 'win32'
    }
  )
  if (!latest) return <>{props.children}</>

  return (
    <>
      {openModal && (
        <UpdaterModal
          {...latest}
          onClose={() => {
            setOpenModal(false)
          }}
        />
      )}
      {iconOnly ? (
        <Button
          isIconOnly
          variant="flat"
          className={`fixed rounded-full app-nodrag`}
          color="danger"
          size="md"
          onPress={() => {
            setOpenModal(true)
          }}
        >
          <MdNewReleases className="text-[35px]" />
        </Button>
      ) : (
        <Button
          className={
            platform === 'win32'
              ? 'ml-1 app-nodrag'
              : `fixed left-[85px] app-nodrag ${!useWindowFrame && platform === 'darwin' ? 'ml-[60px]' : ''}`
          }
          color="danger"
          size="sm"
          onPress={() => {
            setOpenModal(true)
          }}
        >
          v{latest.version}
        </Button>
      )}
    </>
  )
}

export default UpdaterButton
