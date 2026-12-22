import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import { StrictMode } from 'react'
import { beforeEach, describe, expect, it, vi } from 'vitest'

vi.mock('@renderer/components/base/mihomo-icon', () => ({ default: () => <div /> }))
vi.mock('./main-runtime', () => ({
  default: ({ recoveryError }: { recoveryError?: string }) => (
    <div>runtime{recoveryError && <span>{recoveryError}</span>}</div>
  )
}))
vi.mock('react-i18next', () => ({
  useTranslation: () => ({ t: (_key: string, fallback: string) => fallback })
}))
vi.mock('@renderer/platform/tun', () => ({ recoverTunOnWebviewReady: vi.fn() }))
vi.mock('@renderer/platform/config', () => ({
  getAppConfig: vi.fn(),
  getControledMihomoConfig: vi.fn(),
  getProfileConfig: vi.fn(),
  getOverrideConfig: vi.fn()
}))
vi.mock('@renderer/platform/migration', () => ({
  getLegacyMigrationState: vi.fn(),
  discoverLegacyData: vi.fn(),
  runLegacyMigration: vi.fn(),
  skipLegacyMigration: vi.fn()
}))

import MainBootstrap from './main-bootstrap'
import { recoverTunOnWebviewReady } from '@renderer/platform/tun'
import { getAppConfig } from '@renderer/platform/config'
import {
  getLegacyMigrationState,
  discoverLegacyData,
  runLegacyMigration,
  skipLegacyMigration
} from '@renderer/platform/migration'

describe('MainBootstrap', () => {
  beforeEach(() => {
    vi.resetAllMocks()
    vi.mocked(getLegacyMigrationState).mockResolvedValue({
      status: 'not_started',
      decision: 'pending'
    })
    vi.mocked(discoverLegacyData).mockResolvedValue([])
  })

  it('initializes a new user and recovers once under StrictMode', async () => {
    render(
      <StrictMode>
        <MainBootstrap />
      </StrictMode>
    )
    expect(await screen.findByText('runtime')).toBeInTheDocument()
    expect(getAppConfig).toHaveBeenCalledTimes(1)
    expect(recoverTunOnWebviewReady).toHaveBeenCalledTimes(1)
  })

  it('waits for an explicit migration choice before loading configuration', async () => {
    vi.mocked(discoverLegacyData).mockResolvedValue(['/legacy'])
    render(<MainBootstrap />)
    fireEvent.click(
      await screen.findByRole('button', { name: '/legacy' }).then((button) => {
        expect(getAppConfig).not.toHaveBeenCalled()
        expect(recoverTunOnWebviewReady).not.toHaveBeenCalled()
        vi.mocked(runLegacyMigration).mockResolvedValue({
          status: 'completed',
          decision: 'pending'
        })
        vi.mocked(getLegacyMigrationState).mockResolvedValue({
          status: 'completed',
          decision: 'pending'
        })
        return button
      })
    )
    expect(await screen.findByText('runtime')).toBeInTheDocument()
    expect(runLegacyMigration).toHaveBeenCalledWith('/legacy')
  })

  it('persists a fresh-configuration choice before initializing', async () => {
    vi.mocked(discoverLegacyData).mockResolvedValue(['/legacy'])
    render(<MainBootstrap />)
    const button = await screen.findByRole('button', { name: 'Start with a new configuration' })
    vi.mocked(skipLegacyMigration).mockResolvedValue({ status: 'not_started', decision: 'skipped' })
    vi.mocked(getLegacyMigrationState).mockResolvedValue({
      status: 'not_started',
      decision: 'skipped'
    })
    fireEvent.click(button)
    expect(await screen.findByText('runtime')).toBeInTheDocument()
    expect(skipLegacyMigration).toHaveBeenCalledTimes(1)
  })

  it('shows configuration failure and retries without a blank screen', async () => {
    vi.mocked(getAppConfig).mockRejectedValueOnce(new Error('configuration unavailable'))
    render(<MainBootstrap />)
    expect(await screen.findByRole('alert')).toHaveTextContent('configuration unavailable')
    expect(recoverTunOnWebviewReady).not.toHaveBeenCalled()
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }))
    expect(await screen.findByText('runtime')).toBeInTheDocument()
  })

  it('keeps repair controls accessible when core recovery fails', async () => {
    vi.mocked(recoverTunOnWebviewReady).mockRejectedValueOnce(new Error('core unavailable'))
    render(<MainBootstrap />)
    expect(await screen.findByText('core unavailable')).toBeInTheDocument()
  })

  it('offers the recorded failed source for retry and cannot skip it', async () => {
    vi.mocked(getLegacyMigrationState).mockResolvedValue({
      status: 'failed',
      decision: 'pending',
      source: '/missing-legacy',
      errors: [{ code: 'io', message: 'source missing', retryable: true }]
    })
    render(<MainBootstrap />)
    expect(await screen.findByRole('button', { name: '/missing-legacy' })).toBeInTheDocument()
    expect(
      screen.queryByRole('button', { name: 'Start with a new configuration' })
    ).not.toBeInTheDocument()
    await waitFor(() => expect(screen.getByRole('alert')).toHaveTextContent('source missing'))
    expect(getAppConfig).not.toHaveBeenCalled()
  })
})
