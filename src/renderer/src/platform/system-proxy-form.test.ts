import { describe, expect, it } from 'vitest'
import { reconcileSystemProxyForm, systemProxyFormValues } from './system-proxy-form'

const defaults = ['localhost']
const defaultPac = 'function FindProxyForURL() { return "DIRECT"; }'

describe('system proxy form synchronization', () => {
  it('hydrates undefined startup config when the real config arrives', () => {
    const initial = systemProxyFormValues(undefined, defaults, defaultPac)
    const incoming: ISysProxyConfig = {
      enable: true,
      host: 'proxy.internal',
      mode: 'auto',
      bypass: ['corp.internal'],
      pacScript: 'function FindProxyForURL() { return "PROXY proxy.internal:80"; }'
    }

    expect(reconcileSystemProxyForm(initial, false, incoming, defaults, defaultPac)).toEqual({
      enable: true,
      host: 'proxy.internal',
      mode: 'auto',
      bypass: ['corp.internal'],
      pacScript: incoming.pacScript
    })
  })

  it('replaces clean values on external config updates', () => {
    const current = systemProxyFormValues(
      { enable: false, host: 'old', mode: 'manual' },
      defaults,
      defaultPac
    )
    const incoming = { enable: true, host: 'new', mode: 'manual' as const }

    expect(reconcileSystemProxyForm(current, false, incoming, defaults, defaultPac).host).toBe(
      'new'
    )
  })

  it('preserves dirty local edits when external config updates', () => {
    const current = {
      ...systemProxyFormValues(undefined, defaults, defaultPac),
      host: 'unsaved.local'
    }
    const incoming = { enable: true, host: 'external', mode: 'manual' as const }

    expect(reconcileSystemProxyForm(current, true, incoming, defaults, defaultPac)).toBe(current)
  })

  it('uses stable defaults when config fields are absent', () => {
    expect(systemProxyFormValues(undefined, defaults, defaultPac)).toEqual({
      enable: false,
      host: '',
      bypass: defaults,
      mode: 'manual',
      pacScript: defaultPac
    })
  })
})
