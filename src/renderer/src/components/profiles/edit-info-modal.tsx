import {
  cn,
  Modal,
  ModalContent,
  ModalHeader,
  ModalBody,
  ModalFooter,
  Button,
  Input,
  Dropdown,
  DropdownTrigger,
  Switch,
  DropdownMenu,
  DropdownItem
} from '@heroui/react'
import React, { useRef, useState } from 'react'
import { useOverrideConfig } from '@renderer/hooks/use-override-config'
import { type ProfilePicker, ProfileFileInput } from './profile-file-input'
import { MdDeleteForever } from 'react-icons/md'
import { FaPlus } from 'react-icons/fa6'
import { useTranslation } from 'react-i18next'
import SettingItem from '../base/base-setting-item'
import { nextUpdate } from '@renderer/platform/profile-scheduler'
import { platform } from '@renderer/utils/init'
import { overridesAvailable } from '@renderer/platform/features'

interface Props {
  item: IProfileItem
  mode?: 'edit' | 'import'
  updateProfileItem?: (item: IProfileItem, expected: IProfileItem) => Promise<void>
  addProfileItem?: (item: Partial<IProfileItem>) => Promise<void>
  onClose: () => void
}
const EditInfoModal: React.FC<Props> = (props) => {
  const { item, mode = 'edit', updateProfileItem, addProfileItem, onClose } = props
  const { overrideConfig } = useOverrideConfig()
  const { items: overrideItems = [] } = overrideConfig || {}
  const [original] = useState(item)
  const [values, setValues] = useState({
    ...item
  })
  const inputWidth = 'w-[400px] md:w-[400px] lg:w-[600px] xl:w-[800px]'
  const { t } = useTranslation()
  const isImportMode = mode === 'import'
  const fileInput = useRef<ProfilePicker>(null)
  const [saving, setSaving] = useState(false)
  const remote = values.type === 'remote'
  const [openedAt] = useState(() => Date.now())
  const validInterval = !values.autoUpdate || !!nextUpdate(values.interval, openedAt)
  const canSave = remote
    ? Boolean(values.url?.trim()) && validInterval
    : !isImportMode || Boolean(values.file?.trim())

  const onSave = async (): Promise<void> => {
    if (!canSave || saving) return
    setSaving(true)
    try {
      const updatedItem = {
        ...values,
        override:
          !overridesAvailable || !overrideConfig
            ? values.override
            : values.override?.filter(
                (i) =>
                  overrideItems.find((t) => t.id === i) &&
                  !overrideItems.find((t) => t.id === i)?.global
              )
      }
      if (isImportMode) {
        if (!addProfileItem) throw new Error('Missing profile import handler')
        await addProfileItem(
          remote
            ? { ...updatedItem, id: undefined, file: undefined }
            : {
                type: 'local',
                name: values.name,
                file: values.file,
                override: updatedItem.override
              }
        )
      } else {
        if (!updateProfileItem) throw new Error('Missing profile update handler')
        await updateProfileItem(updatedItem, original)
      }
      onClose()
    } catch {
      // The profile hook reports the failure. Keep the unsaved draft open.
    } finally {
      setSaving(false)
    }
  }

  return (
    <Modal
      backdrop="blur"
      size="5xl"
      classNames={{
        backdrop: 'top-[48px]',
        base: 'w-[600px] md:w-[600px] lg:w-[800px] xl:w-[1024px]'
      }}
      hideCloseButton
      isOpen={true}
      onOpenChange={() => {
        if (!saving) onClose()
      }}
      scrollBehavior="inside"
    >
      <ModalContent>
        <ProfileFileInput
          ref={fileInput}
          onImport={({ name, content }) => {
            setValues((values) => ({
              ...values,
              type: 'local',
              file: content,
              name: values.name || name
            }))
          }}
        />
        <ModalHeader className="flex app-drag">
          {isImportMode ? t('profiles.import') : t('profiles.editInfo.title')}
        </ModalHeader>
        <ModalBody>
          <SettingItem title={t('profiles.editInfo.name')}>
            <Input
              size="sm"
              className={cn(inputWidth)}
              value={values.name}
              onValueChange={(v) => {
                setValues({ ...values, name: v })
              }}
            />
          </SettingItem>
          {isImportMode && (
            <SettingItem title={t('profiles.editInfo.type')}>
              <div className="flex gap-2">
                {(['remote', 'local'] as const).map((type) => (
                  <Button
                    key={type}
                    size="sm"
                    color={values.type === type ? 'primary' : 'default'}
                    onPress={() => setValues({ ...values, type, interval: values.interval ?? 60 })}
                  >
                    {t('profiles.' + type)}
                  </Button>
                ))}
              </div>
            </SettingItem>
          )}
          {remote && (
            <>
              <SettingItem title={t('profiles.editInfo.url')}>
                <Input
                  size="sm"
                  className={inputWidth}
                  aria-label={t('profiles.editInfo.url')}
                  value={values.url ?? ''}
                  placeholder={t('profiles.input.placeholder')}
                  onValueChange={(url) => {
                    let authToken = values.authToken
                    if (platform === 'win32' && authToken && values.url) {
                      // Never forward a stored credential to a replacement provider.
                      try {
                        if (new URL(url).origin !== new URL(values.url).origin) authToken = ''
                      } catch {
                        authToken = ''
                      }
                    }
                    setValues({ ...values, url, authToken })
                  }}
                />
              </SettingItem>
              {platform === 'win32' && !isImportMode && !values.substore && (
                <p className="text-xs text-default-500">{t('profiles.editInfo.refreshHint')}</p>
              )}
              {!values.substore && (
                <>
                  <SettingItem title={t('profiles.editInfo.authToken')}>
                    <Input
                      size="sm"
                      type="password"
                      autoComplete="off"
                      className={inputWidth}
                      aria-label={t('profiles.editInfo.authToken')}
                      value={values.authToken ?? ''}
                      onValueChange={(authToken) => setValues({ ...values, authToken })}
                    />
                  </SettingItem>
                  <SettingItem title={t('profiles.editInfo.userAgent')}>
                    <Input
                      size="sm"
                      className={inputWidth}
                      aria-label={t('profiles.editInfo.userAgent')}
                      value={values.userAgent ?? ''}
                      onValueChange={(userAgent) => setValues({ ...values, userAgent })}
                    />
                  </SettingItem>
                  <SettingItem title={t('profiles.editInfo.useProxy')}>
                    <Switch
                      aria-label={t('profiles.editInfo.useProxy')}
                      isSelected={!!values.useProxy}
                      onValueChange={(useProxy) => setValues({ ...values, useProxy })}
                    />
                  </SettingItem>
                </>
              )}
              <SettingItem title={t('profiles.editInfo.autoUpdate')}>
                <Switch
                  aria-label={t('profiles.editInfo.autoUpdate')}
                  isSelected={!!values.autoUpdate}
                  onValueChange={(autoUpdate) =>
                    setValues({ ...values, autoUpdate, interval: values.interval || 60 })
                  }
                />
              </SettingItem>
              {values.autoUpdate && (
                <SettingItem title={t('profiles.editInfo.interval')}>
                  <Input
                    size="sm"
                    className={inputWidth}
                    aria-label={t('profiles.editInfo.interval')}
                    value={String(values.interval ?? '')}
                    isInvalid={!validInterval}
                    description={t('profiles.editInfo.intervalHint')}
                    onValueChange={(interval) => setValues({ ...values, interval })}
                  />
                </SettingItem>
              )}
            </>
          )}
          {isImportMode && !remote && (
            <SettingItem title={t('profiles.editInfo.file')}>
              <div className={cn(inputWidth, 'flex justify-end')}>
                <Button
                  size="sm"
                  variant={values.file ? 'flat' : 'solid'}
                  onPress={() => fileInput.current?.open()}
                >
                  {values.file
                    ? values.name || t('profiles.editInfo.selectFile')
                    : t('profiles.editInfo.selectFile')}
                </Button>
              </div>
            </SettingItem>
          )}
          {overridesAvailable && (
            <SettingItem title={t('profiles.editInfo.override.title')}>
              <div>
                {overrideItems
                  .filter((i) => i.global)
                  .map((i) => {
                    return (
                      <div className="flex mb-2" key={i.id}>
                        <Button disabled fullWidth variant="flat" size="sm">
                          {i.name} ({t('profiles.editInfo.override.global')})
                        </Button>
                      </div>
                    )
                  })}
                {values.override?.map((i) => {
                  if (!overrideItems.find((t) => t.id === i)) return null
                  if (overrideItems.find((t) => t.id === i)?.global) return null
                  return (
                    <div className="flex mb-2" key={i}>
                      <Button disabled fullWidth variant="flat" size="sm">
                        {overrideItems.find((t) => t.id === i)?.name}
                      </Button>
                      <Button
                        color="warning"
                        variant="flat"
                        className="ml-2"
                        size="sm"
                        onPress={() => {
                          setValues({
                            ...values,
                            override: values.override?.filter((t) => t !== i)
                          })
                        }}
                      >
                        <MdDeleteForever className="text-lg" />
                      </Button>
                    </div>
                  )
                })}
                <Dropdown>
                  <DropdownTrigger>
                    <Button fullWidth size="sm" variant="flat" color="default">
                      <FaPlus />
                    </Button>
                  </DropdownTrigger>
                  <DropdownMenu
                    emptyContent={t('profiles.editInfo.override.noAvailable')}
                    onAction={(key) => {
                      setValues({
                        ...values,
                        override: Array.from(values.override || []).concat(key.toString())
                      })
                    }}
                  >
                    {overrideItems
                      .filter((i) => !values.override?.includes(i.id) && !i.global)
                      .map((i) => (
                        <DropdownItem key={i.id}>{i.name}</DropdownItem>
                      ))}
                  </DropdownMenu>
                </Dropdown>
              </div>
            </SettingItem>
          )}
        </ModalBody>
        <ModalFooter>
          <Button size="sm" variant="light" isDisabled={saving} onPress={onClose}>
            {t('common.cancel')}
          </Button>
          <Button
            size="sm"
            color="primary"
            isLoading={saving}
            isDisabled={!canSave || saving}
            onPress={onSave}
          >
            {isImportMode ? t('profiles.import') : t('common.save')}
          </Button>
        </ModalFooter>
      </ModalContent>
    </Modal>
  )
}

export default EditInfoModal
