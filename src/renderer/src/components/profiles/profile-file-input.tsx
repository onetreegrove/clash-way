import { forwardRef } from 'react'
import { toast } from '../base/toast'

interface Props {
  onImport: (file: { name: string; content: string }) => Promise<void> | void
}

export const ProfileFileInput = forwardRef<HTMLInputElement, Props>(({ onImport }, ref) => (
  <input
    ref={ref}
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
))
ProfileFileInput.displayName = 'ProfileFileInput'

export async function readProfileFile(file: File): Promise<{ name: string; content: string }> {
  if (!/\.ya?ml$/i.test(file.name)) throw new Error('A YAML profile is required')
  if (file.size > 10 * 1024 * 1024) throw new Error('Profile exceeds the 10 MiB limit')
  return { name: file.name, content: await file.text() }
}
