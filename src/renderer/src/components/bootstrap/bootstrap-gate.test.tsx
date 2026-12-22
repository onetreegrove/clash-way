import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

vi.mock('@renderer/platform/app-info', () => ({
  getAppInfo: vi.fn().mockResolvedValue({ version: '1.9.6', platform: 'darwin' })
}))

import BootstrapGate from './bootstrap-gate'
import { getAppInfo } from '@renderer/platform/app-info'

describe('BootstrapGate', () => {
  it('renders children after app information resolves', async () => {
    render(
      <BootstrapGate>
        <div>ready</div>
      </BootstrapGate>
    )

    expect(await screen.findByText('ready')).toBeInTheDocument()
  })

  it('keeps children hidden until app information resolves', async () => {
    let resolveAppInfo!: (value: { version: string; platform: 'darwin' }) => void
    const appInfo = new Promise<{ version: string; platform: 'darwin' }>((resolve) => {
      resolveAppInfo = resolve
    })
    vi.mocked(getAppInfo).mockReturnValueOnce(appInfo)

    render(
      <BootstrapGate>
        <div>ready</div>
      </BootstrapGate>
    )

    expect(screen.queryByText('ready')).not.toBeInTheDocument()

    resolveAppInfo({ version: '1.9.6', platform: 'darwin' })

    expect(await screen.findByText('ready')).toBeInTheDocument()
  })

  it('keeps children hidden when app information rejects', async () => {
    const consoleError = vi.spyOn(console, 'error').mockImplementation(() => undefined)
    vi.mocked(getAppInfo).mockRejectedValueOnce(new Error('app info unavailable'))

    render(
      <BootstrapGate>
        <div>ready</div>
      </BootstrapGate>
    )

    await waitFor(() => expect(getAppInfo).toHaveBeenCalled())

    expect(screen.queryByText('ready')).not.toBeInTheDocument()
    expect(consoleError).not.toHaveBeenCalled()
    consoleError.mockRestore()
  })

  it('shows the startup error and makes retry usable', async () => {
    vi.mocked(getAppInfo).mockRejectedValueOnce(new Error('app info unavailable'))
    render(
      <BootstrapGate>
        <div>recovered</div>
      </BootstrapGate>
    )
    expect(await screen.findByRole('alert')).toHaveTextContent('app info unavailable')
    fireEvent.click(screen.getByRole('button'))
    expect(await screen.findByText('recovered')).toBeInTheDocument()
  })
})
