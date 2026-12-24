import { errorMessage } from '@renderer/utils/error-message'
import { Modal, ModalContent, ModalHeader, ModalBody, ModalFooter, Button } from '@heroui/react'
import React, { useEffect, useState } from 'react'
import { getProfileStr, setProfileStr } from '@renderer/utils/ipc'
import { useNavigate } from 'react-router-dom'
import { useTranslation } from 'react-i18next'
import { BaseEditor } from '../base/base-editor'

interface Props {
  id: string
  onClose: () => void
}

const EditFileModal: React.FC<Props> = (props) => {
  const { id, onClose } = props
  const [original, setOriginal] = useState<string>()
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState('')
  const [currData, setCurrData] = useState('')
  const navigate = useNavigate()
  const { t } = useTranslation()

  useEffect(() => {
    let active = true
    void getProfileStr(id)
      .then((content) => {
        if (!active) return
        setOriginal(content)
        setCurrData(content)
      })
      .catch((e) => {
        if (active) setError(errorMessage(e))
      })
    return () => {
      active = false
    }
  }, [id])

  return (
    <Modal
      backdrop="blur"
      classNames={{ backdrop: 'top-[48px]' }}
      size="5xl"
      hideCloseButton
      isOpen={true}
      onOpenChange={() => {
        if (!saving) onClose()
      }}
      scrollBehavior="inside"
    >
      <ModalContent className="h-full w-[calc(100%-100px)]">
        <ModalHeader className="flex pb-0 app-drag">
          <div className="flex justify-start">
            <div className="flex items-center">{t('profiles.editFile.title')}</div>
            <small className="ml-2 text-foreground-500">
              {t('profiles.editFile.notice')}
              <Button
                size="sm"
                color="primary"
                variant="light"
                className="app-nodrag"
                onPress={() => {
                  navigate('/override')
                }}
              >
                {t('profiles.editFile.override')}
              </Button>
              {t('profiles.editFile.feature')}
            </small>
          </div>
        </ModalHeader>
        <ModalBody className="h-full">
          {error && (
            <p role="alert" className="break-words text-danger">
              {error}
            </p>
          )}
          {original !== undefined && (
            <BaseEditor
              language="yaml"
              readOnly={saving}
              value={currData}
              onChange={(value) => setCurrData(value)}
            />
          )}
        </ModalBody>
        <ModalFooter className="pt-0">
          <Button size="sm" variant="light" isDisabled={saving} onPress={onClose}>
            {t('common.cancel')}
          </Button>
          <Button
            size="sm"
            color="primary"
            isLoading={saving}
            isDisabled={original === undefined || saving}
            onPress={async () => {
              if (original === undefined || saving) return
              setSaving(true)
              setError('')
              try {
                await setProfileStr(id, currData, original)
                onClose()
              } catch (e) {
                setError(String(e) === 'profileChanged' ? t('profiles.changed') : errorMessage(e))
              } finally {
                setSaving(false)
              }
            }}
          >
            {t('common.confirm')}
          </Button>
        </ModalFooter>
      </ModalContent>
    </Modal>
  )
}

export default EditFileModal
