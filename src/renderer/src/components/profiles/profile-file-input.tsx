import { forwardRef, useImperativeHandle, useRef } from 'react'
import { invokeCommand } from '@renderer/platform/tauri'
import { platform } from '@renderer/utils/init'
import { toast } from '../base/toast'

interface ProfileFile {
  name: string
  content: string
}

interface Props {
  onImport: (file: ProfileFile) => Promise<void> | void
}

export interface ProfilePicker {
  open: () => void
}

export const ProfileFileInput = forwardRef<ProfilePicker, Props>(({ onImport }, ref) => {
  const input = useRef<HTMLInputElement>(null)
  const picking = useRef(false)

  useImperativeHandle(ref, () => ({
    open() {
      if (platform !== 'win32') {
        input.current?.click()
        return
      }
      if (picking.current) return
      picking.current = true
      void invokeCommand<ProfileFile | null>('pick_profile_file')
        .then((file) => file && onImport(file))
        .catch((error: unknown) => toast.error(String(error)))
        .finally(() => {
          picking.current = false
        })
    }
  }))

  if (platform === 'win32') return null
  return (
    <input
      ref={input}
      type="file"
      accept=".yaml,.yml"
      hidden
      onChange={(event) => {
        const file = event.currentTarget.files?.[0]
        event.currentTarget.value = ''
        if (!file) return
        void readProfileFile(file)
          .then(onImport)
          .catch((error: unknown) => toast.error(String(error)))
      }}
    />
  )
})
ProfileFileInput.displayName = 'ProfileFileInput'

export async function readProfileFile(file: File): Promise<ProfileFile> {
  if (!/\.ya?ml$/i.test(file.name)) throw new Error('A YAML profile is required')
  if (file.size > 10 * 1024 * 1024) throw new Error('Profile exceeds the 10 MiB limit')
  return { name: file.name, content: await file.text() }
}
