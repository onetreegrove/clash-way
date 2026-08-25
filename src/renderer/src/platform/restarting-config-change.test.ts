import { describe, expect, it, vi } from 'vitest'
import {
  persistMixedPortEnabled,
  runMixedPortToggle,
  runRestartingConfigChange
} from './restarting-config-change'

describe('restarting Mihomo config changes', () => {
  it('runs dependent OS refresh only after the core adopts the persisted config', async () => {
    const order: string[] = []
    await runRestartingConfigChange(
      { 'mixed-port': 7891 },
      async () => {
        order.push('persist')
      },
      async () => {
        order.push('core')
      },
      async () => {
        order.push('proxy')
      }
    )
    expect(order).toEqual(['persist', 'core', 'proxy'])
  })

  it('rejects and does not refresh the OS proxy when core adoption fails', async () => {
    const refreshProxy = vi.fn()
    await expect(
      runRestartingConfigChange(
        { 'mixed-port': 7891 },
        async () => undefined,
        async () => {
          throw new Error('restart failed')
        },
        refreshProxy
      )
    ).rejects.toThrow('restart failed')
    expect(refreshProxy).not.toHaveBeenCalled()
  })

  it('enables the current system proxy only after the core adopts mixed-port', async () => {
    const order: string[] = []
    await runMixedPortToggle(
      true,
      7891,
      true,
      async () => {
        order.push('app')
      },
      async (patch, afterCoreAdopted) => {
        expect(patch).toEqual({ 'mixed-port': 7891 })
        order.push('core')
        await afterCoreAdopted?.()
      },
      async (enable) => {
        order.push(`proxy:${enable}`)
      }
    )
    expect(order).toEqual(['app', 'core', 'proxy:true'])
  })

  it('does not enable system proxy when mixed-port is enabled but proxy is off', async () => {
    const triggerProxy = vi.fn()
    await runMixedPortToggle(
      true,
      7891,
      false,
      async () => undefined,
      async (_patch, afterCoreAdopted) => afterCoreAdopted?.(),
      triggerProxy
    )
    expect(triggerProxy).not.toHaveBeenCalled()
  })

  it('disables system proxy only after the core adopts mixed-port zero', async () => {
    const order: string[] = []
    await runMixedPortToggle(
      false,
      7891,
      true,
      async () => {
        order.push('app')
      },
      async (patch, afterCoreAdopted) => {
        expect(patch).toEqual({ 'mixed-port': 0 })
        order.push('core')
        await afterCoreAdopted?.()
      },
      async (enable) => {
        order.push(`proxy:${enable}`)
      }
    )
    expect(order).toEqual(['app', 'core', 'proxy:false'])
  })

  it('does not disable system proxy when mixed-port and proxy are already off', async () => {
    const triggerProxy = vi.fn()
    await runMixedPortToggle(
      false,
      7891,
      false,
      async () => undefined,
      async (_patch, afterCoreAdopted) => afterCoreAdopted?.(),
      triggerProxy
    )
    expect(triggerProxy).not.toHaveBeenCalled()
  })

  it('does not adopt core or proxy state when switch persistence fails', async () => {
    const applyRestartingChange = vi.fn()
    const triggerProxy = vi.fn()

    await expect(
      runMixedPortToggle(
        true,
        7891,
        true,
        async () => {
          throw new Error('app config write failed')
        },
        applyRestartingChange,
        triggerProxy
      )
    ).rejects.toThrow('app config write failed')
    expect(applyRestartingChange).not.toHaveBeenCalled()
    expect(triggerProxy).not.toHaveBeenCalled()
  })

  it('reports and rethrows direct app config persistence failures', async () => {
    const error = new Error('app config write failed')
    const report = vi.fn().mockResolvedValue(undefined)

    await expect(
      persistMixedPortEnabled(
        true,
        async () => {
          throw error
        },
        report
      )
    ).rejects.toBe(error)

    expect(report).toHaveBeenCalledWith(error)
  })
  it('does not change system proxy when mixed-port core adoption fails', async () => {
    const triggerProxy = vi.fn()
    await expect(
      runMixedPortToggle(
        false,
        7891,
        true,
        async () => undefined,
        async () => {
          throw new Error('restart failed')
        },
        triggerProxy
      )
    ).rejects.toThrow('restart failed')
    expect(triggerProxy).not.toHaveBeenCalled()
  })
})
