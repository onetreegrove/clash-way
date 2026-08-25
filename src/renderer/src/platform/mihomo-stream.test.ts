import { describe, expect, it } from 'vitest'
import { shouldApplyPausableMihomoPayload } from './mihomo-stream'

describe('pausable Mihomo stream consumers', () => {
  it('always applies null invalidation while paused', () => {
    expect(shouldApplyPausableMihomoPayload(null, true)).toBe(true)
  })

  it('freezes only non-null frames while paused', () => {
    expect(shouldApplyPausableMihomoPayload({ connections: [] }, true)).toBe(false)
    expect(shouldApplyPausableMihomoPayload({ connections: [] }, false)).toBe(true)
  })
})
