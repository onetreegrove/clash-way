import { act, fireEvent, render, screen } from '@testing-library/react'
import { it, expect, vi } from 'vitest'
import FloatingApp from './FloatingApp'
import { showMainWindow } from './platform/desktop'
import { getSystemProxyState, listenSystemProxyState } from './platform/system-proxy'

vi.mock('./platform/desktop', () => ({ showMainWindow: vi.fn().mockResolvedValue(undefined) }))
vi.mock('./platform/system-proxy', () => ({
  getSystemProxyState: vi.fn(),
  listenSystemProxyState: vi.fn()
}))
vi.mock('./platform/mihomo', () => ({ listenMihomoTraffic: vi.fn().mockResolvedValue(() => {}) }))
vi.mock('./hooks/use-app-config', () => ({ useAppConfig: () => ({ appConfig: {} }) }))
vi.mock('./hooks/use-tun-state', () => ({ useTunState: () => null }))
vi.mock('./components/base/mihomo-icon', () => ({ default: () => null }))

it('opens the main window and keeps the newest proxy event through a late snapshot', async () => {
  const initial = { enabled: false, recovering: false, services: [], mode: null, pacPort: null }
  let finish!: (value: ISystemProxyState) => void
  const cleanup = vi.fn()
  vi.mocked(getSystemProxyState).mockImplementation(
    () =>
      new Promise((resolve) => {
        finish = resolve
      })
  )
  vi.mocked(listenSystemProxyState).mockResolvedValue(cleanup)
  const view = render(<FloatingApp />)
  const button = screen.getByRole('button', { name: 'Clash Way' })
  fireEvent.click(button)
  expect(showMainWindow).toHaveBeenCalledTimes(1)
  await act(async () => {
    await Promise.resolve()
  })
  await act(async () => {
    vi.mocked(listenSystemProxyState).mock.calls[0][0]({ ...initial, enabled: true })
    finish(initial)
  })
  expect(button).toHaveClass('bg-primary')
  view.unmount()
  expect(cleanup).toHaveBeenCalledTimes(1)
})
