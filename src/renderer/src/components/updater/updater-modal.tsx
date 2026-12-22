import { Button, Modal, ModalContent, ModalHeader, ModalBody, ModalFooter } from '@heroui/react'
import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import { invokeCommand } from '@renderer/platform/tauri'
import { toast } from '@renderer/components/base/toast'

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
  const install = async (): Promise<void> => {
    setBusy(true)
    try {
      if (manual) await invokeCommand('open_release')
      else await invokeCommand('install_update', { version })
      onClose()
    } catch (error) {
      toast.error(String(error))
    } finally {
      setBusy(false)
    }
  }
  return (
    <Modal
      isOpen
      isDismissable={!busy}
      hideCloseButton={busy}
      onClose={onClose}
      scrollBehavior="inside"
    >
      <ModalContent>
        <ModalHeader>Clash Way v{version}</ModalHeader>
        <ModalBody>
          <p className="whitespace-pre-wrap break-words">{changelog}</p>
        </ModalBody>
        <ModalFooter>
          <Button color="primary" isLoading={busy} onPress={() => void install()}>
            {manual ? 'GitHub Releases' : t('extensions.install', 'Verify, install and quit')}
          </Button>
        </ModalFooter>
      </ModalContent>
    </Modal>
  )
}
