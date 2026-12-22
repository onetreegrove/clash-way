import { describe, expect, it, vi } from 'vitest'
import { readProfileFile } from './profile-file-input'

describe('profile file import', () => {
  it('preserves YAML bytes and accepts uppercase extensions', async () => {
    const content = 'proxies: []\nrules:\n  - MATCH,DIRECT\n'
    const file = new File([content], 'profile.YAML')
    await expect(readProfileFile(file)).resolves.toEqual({ name: 'profile.YAML', content })
  })

  it('rejects oversized files before reading their contents', async () => {
    const text = vi.fn()
    const file = { name: 'profile.yaml', size: 10 * 1024 * 1024 + 1, text } as unknown as File
    await expect(readProfileFile(file)).rejects.toThrow('10 MiB')
    expect(text).not.toHaveBeenCalled()
  })

  it('rejects non-YAML files', async () => {
    await expect(readProfileFile(new File(['hello'], 'profile.txt'))).rejects.toThrow('YAML')
  })
})
