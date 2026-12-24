import {
  Button,
  Divider,
  Dropdown,
  DropdownItem,
  DropdownMenu,
  DropdownTrigger
} from '@heroui/react'
import BasePage from '@renderer/components/base/base-page'
import { toast } from '@renderer/components/base/toast'
import ProfileItem from '@renderer/components/profiles/profile-item'
import EditInfoModal from '@renderer/components/profiles/edit-info-modal'
import { useProfileConfig } from '@renderer/hooks/use-profile-config'
import {
  type ProfilePicker,
  ProfileFileInput,
  readProfileFile
} from '@renderer/components/profiles/profile-file-input'
import { useEffect, useRef, useState } from 'react'
import {
  DndContext,
  closestCenter,
  PointerSensor,
  useSensor,
  useSensors,
  DragEndEvent
} from '@dnd-kit/core'
import { SortableContext, arrayMove } from '@dnd-kit/sortable'
import { FaPlus } from 'react-icons/fa6'
import { useTranslation } from 'react-i18next'

const Profiles: React.FC = () => {
  const { t } = useTranslation()
  const {
    profileConfig,
    setProfileConfig,
    addProfileItem,
    updateProfileItem,
    removeProfileItem,
    changeCurrentProfile,
    mutateProfileConfig
  } = useProfileConfig()
  const { current, items } = profileConfig || {}
  const sortedItems = items ?? []
  const sorting = useRef(false)
  const [openInfoImport, setOpenInfoImport] = useState(false)
  const [fileOver, setFileOver] = useState(false)
  const sensors = useSensors(useSensor(PointerSensor))
  const pageRef = useRef<HTMLDivElement>(null)
  const fileInput = useRef<ProfilePicker>(null)

  const onDragEnd = async (event: DragEndEvent): Promise<void> => {
    const { active, over } = event
    if (sorting.current || !over || active.id === over.id) return
    const from = sortedItems.findIndex((item) => item.id === active.id)
    const to = sortedItems.findIndex((item) => item.id === over.id)
    if (from < 0 || to < 0) return
    sorting.current = true
    try {
      // Render only committed data. A failed or stale drag cannot mask a refresh.
      await setProfileConfig({ current, items: arrayMove(sortedItems, from, to) })
    } catch {
      // The profile hook reports the error and reloads the persisted order.
    } finally {
      sorting.current = false
    }
  }

  const importLocal = async (file: { name: string; content: string }): Promise<void> => {
    try {
      await addProfileItem({ name: file.name, type: 'local', file: file.content })
    } catch {
      // The profile hook already reported this import error.
    }
  }

  const importRef = useRef(importLocal)
  useEffect(() => {
    importRef.current = importLocal
  })

  useEffect(() => {
    const element = pageRef.current
    if (!element) return

    const handleDragOver = (e: DragEvent): void => {
      e.preventDefault()
      e.stopPropagation()
      setFileOver(true)
    }

    const handleDragLeave = (e: DragEvent): void => {
      e.preventDefault()
      e.stopPropagation()
      setFileOver(false)
    }

    const handleDrop = async (event: DragEvent): Promise<void> => {
      event.preventDefault()
      event.stopPropagation()
      if (event.dataTransfer?.files.length) {
        const file = event.dataTransfer.files[0]
        try {
          await importRef.current(await readProfileFile(file))
        } catch (e) {
          toast.error(String(e))
        }
      }
      setFileOver(false)
    }

    element.addEventListener('dragover', handleDragOver)
    element.addEventListener('dragleave', handleDragLeave)
    element.addEventListener('drop', handleDrop)

    return (): void => {
      element.removeEventListener('dragover', handleDragOver)
      element.removeEventListener('dragleave', handleDragLeave)
      element.removeEventListener('drop', handleDrop)
    }
  }, [])

  return (
    <BasePage ref={pageRef} title={t('profiles.title')}>
      <ProfileFileInput ref={fileInput} onImport={importLocal} />
      {openInfoImport && (
        <EditInfoModal
          mode="import"
          item={{
            id: '',
            name: '',
            type: 'remote',
            override: [],
            interval: 60
          }}
          addProfileItem={addProfileItem}
          onClose={() => setOpenInfoImport(false)}
        />
      )}
      <div className="sticky profiles-sticky top-0 z-40 bg-background">
        <div className="flex flex-col gap-2 p-2">
          <div className="flex justify-end gap-2">
            <Dropdown>
              <DropdownTrigger>
                <Button className="new-profile" size="sm" isIconOnly color="primary">
                  <FaPlus />
                </Button>
              </DropdownTrigger>
              <DropdownMenu
                onAction={async (key) => {
                  if (key === 'open') {
                    fileInput.current?.open()
                  } else if (key === 'new') {
                    await importLocal({
                      name: t('profiles.newProfile'),
                      content: 'proxies: []\nproxy-groups: []\nrules: []'
                    })
                  } else if (key === 'import') {
                    setOpenInfoImport(true)
                  }
                }}
              >
                <DropdownItem key="import">{t('profiles.import')}</DropdownItem>
                <DropdownItem key="open">{t('profiles.open')}</DropdownItem>
                <DropdownItem key="new">{t('profiles.new')}</DropdownItem>
              </DropdownMenu>
            </Dropdown>
          </div>
        </div>
        <Divider />
      </div>
      {sortedItems.length === 0 && (
        <div className="flex flex-col items-center gap-4 py-12">
          <p className="text-foreground-500">{t('sider.cards.emptyProfile')}</p>
          <Button
            color="primary"
            startContent={<FaPlus />}
            onPress={() => fileInput.current?.open()}
          >
            {t('profiles.open')}
          </Button>
          <Button variant="flat" onPress={() => setOpenInfoImport(true)}>
            {t('profiles.import')}
          </Button>
        </div>
      )}
      <DndContext sensors={sensors} collisionDetection={closestCenter} onDragEnd={onDragEnd}>
        <div
          className={`${fileOver ? 'blur-sm' : ''} grid sm:grid-cols-2 md:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4 gap-2 m-2`}
        >
          <SortableContext
            items={sortedItems.map((item) => {
              return item.id
            })}
          >
            {sortedItems.map((item) => (
              <ProfileItem
                key={item.id}
                isCurrent={item.id === current}
                isOnly={sortedItems.length === 1}
                removeProfileItem={removeProfileItem}
                mutateProfileConfig={mutateProfileConfig}
                updateProfileItem={updateProfileItem}
                info={item}
                onPress={async () => {
                  await changeCurrentProfile(item.id)
                }}
              />
            ))}
          </SortableContext>
        </div>
      </DndContext>
    </BasePage>
  )
}

export default Profiles
