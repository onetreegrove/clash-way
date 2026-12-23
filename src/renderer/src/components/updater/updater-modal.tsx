import {
  Button,
  Progress,
  Modal,
  ModalContent,
  ModalHeader,
  ModalBody,
  ModalFooter
} from '@heroui/react'
import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import { platform } from '@renderer/utils/init'
import { invokeCommand, progressChannel } from '@renderer/platform/tauri'
import { toast } from '@renderer/components/base/toast'

type UpdateProgress = {
  phase: 'download' | 'verify' | 'shutdown'
  received?: number
  total?: number
}

export interface Release {
  version: string
  changelog: string
  manual?: boolean
}

export default function UpdaterModal({
  version,
  changelog,
  manual,
  onClose
}: Release & { onClose: () => void }): React.JSX.Element {
  const { t } = useTranslation()
  const [busy, setBusy] = useState(false)
  const windows = platform === 'win32' && !manual
  const [progress, setProgress] = useState<UpdateProgress>({ phase: 'download' })
  const [cancelling, setCancelling] = useState(false)
  const cancel = async (): Promise<void> => {
    setCancelling(true)
    try {
      await invokeCommand('cancel_update')
    } catch (error) {
      setCancelling(false)
      toast.error(String(error))
    }
  }
  const install = async (): Promise<void> => {
    setBusy(true)
    try {
      if (manual) await invokeCommand('open_release')
      else if (windows) {
        setProgress({ phase: 'download' })
        await invokeCommand('install_update', {
          version,
          progress: progressChannel<UpdateProgress>(setProgress)
        })
      } else await invokeCommand('install_update', { version })
      onClose()
    } catch (error) {
      if (!windows || String(error) !== 'cancelled') toast.error(String(error))
    } finally {
      setCancelling(false)
      setBusy(false)
    }
  }
  return (
    <Modal
      isOpen
      isDismissable={!busy}
      hideCloseButton={busy}
      isKeyboardDismissDisabled={windows && busy}
      onClose={onClose}
      scrollBehavior="inside"
    >
      <ModalContent>
        <ModalHeader>Clash Way v{version}</ModalHeader>
        <ModalBody>
          <p className="whitespace-pre-wrap break-words">{changelog}</p>
          {windows && (
            <p className="text-sm text-default-500">
              {t(
                'windowsUpdate.confirm',
                'After verification, Clash Way will restore proxy settings, stop TUN, install the update and restart. Updating an installed TUN service may require administrator approval.'
              )}
            </p>
          )}
          {windows &&
            busy &&
            (progress.phase === 'download' ? (
              <Progress
                label={t('windowsUpdate.download', 'Downloading update')}
                isIndeterminate={!progress.total}
                value={progress.received ?? 0}
                maxValue={progress.total ?? 100}
                showValueLabel={!!progress.total}
              />
            ) : (
              <p role="status">
                {progress.phase === 'verify'
                  ? t('windowsUpdate.verify', 'Verifying signature…')
                  : t('windowsUpdate.shutdown', 'Restoring network settings and closing…')}
              </p>
            ))}
        </ModalBody>
        <ModalFooter>
          {windows && busy && progress.phase === 'download' && (
            <Button variant="flat" isLoading={cancelling} onPress={() => void cancel()}>
              {t('common.cancel')}
            </Button>
          )}
          <Button color="primary" isLoading={busy} onPress={() => void install()}>
            {manual
              ? 'GitHub Releases'
              : windows
                ? t('windowsUpdate.install', 'Download, install and restart')
                : t('extensions.install', 'Verify, install and quit')}
          </Button>
        </ModalFooter>
      </ModalContent>
    </Modal>
  )
}
