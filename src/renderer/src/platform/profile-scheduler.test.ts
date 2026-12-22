import { afterEach, describe, expect, it, vi } from 'vitest'
import { nextUpdate, scheduleProfiles } from './profile-scheduler'
import { refreshProfileItem } from './profiles'
vi.mock('./profiles', () => ({ refreshProfileItem: vi.fn().mockResolvedValue({}) }))

describe('subscription schedules', () => {
  afterEach(() => {
    vi.useRealTimers()
  })
  it('accepts minute intervals and five-part Cron, never seconds', () => {
    const now = new Date(2026, 2, 1, 12, 0).getTime()
    expect(nextUpdate('5', now)).toBe(now + 300_000)
    expect(nextUpdate('*/5 * * * *', now)).toBe(now + 300_000)
    for (const value of [0, -1, '*/1 * * * * *', 'bad'])
      expect(nextUpdate(value, now)).toBeUndefined()
  })
  it('refreshes only opted-in remote profiles and stops on disposal', () => {
    vi.useFakeTimers()
    const remote: IProfileItem = {
      id: 'one',
      type: 'remote',
      name: 'Test',
      interval: 1,
      autoUpdate: true
    }
    const dispose = scheduleProfiles(
      [
        remote,
        { ...remote, id: 'two', type: 'local' },
        { ...remote, id: 'three', autoUpdate: false }
      ],
      vi.fn()
    )
    vi.advanceTimersByTime(60000)
    dispose()
    vi.advanceTimersByTime(60000)
    expect(refreshProfileItem).toHaveBeenCalledExactlyOnceWith('one')
  })
})
