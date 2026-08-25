import { render, waitFor } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

vi.mock('@renderer/components/base/mihomo-icon', () => ({
  default: () => <div data-testid="mihomo-icon" />
}))
vi.mock('@renderer/platform/tun', () => ({
  recoverTunOnWebviewReady: vi.fn().mockResolvedValue({})
}))
vi.mock('@renderer/platform/migration', () => ({
  listenLegacyMigrationState: vi.fn().mockImplementation((handler) => {
    handler({ status: 'completed', decision: 'pending' })
    return Promise.resolve(() => undefined)
  })
}))

import MainBootstrap from './main-bootstrap'
import { recoverTunOnWebviewReady } from '@renderer/platform/tun'

describe('MainBootstrap', () => {
  it('signals main WebView readiness and retries after migration completes', async () => {
    render(<MainBootstrap />)

    await waitFor(() => expect(recoverTunOnWebviewReady).toHaveBeenCalledTimes(2))
  })
})
