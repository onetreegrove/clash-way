import { describe, it, vi, expect } from 'vitest'
import { invokeCommand } from './tauri'
import {
  applyRuntimeSettings,
  updateResource,
  listProviders,
  setSectionControl,
  ruleLines,
  downloadOverride
} from './runtime'
import rust from '../../../../src-tauri/src/lib.rs?raw'
import { availableCards } from './features'
import routes from '../routes/index.tsx?raw'
import { getSiderCardRoute } from '../utils/sider'

vi.mock('./tauri', () => ({ invokeCommand: vi.fn() }))

describe('P1 runtime commands', () => {
  it('keeps provider names as one argument and sends named settings', async () => {
    await listProviders('proxies')
    await updateResource('rules', 'a/b ? 中文')
    await applyRuntimeSettings({ ipv6: false })
    await setSectionControl('controlDns', false)
    await downloadOverride('https://example.org/data.yaml')
    expect(invokeCommand).toHaveBeenCalledWith('update_resource', {
      kind: 'rules',
      name: 'a/b ? 中文'
    })
    expect(invokeCommand).toHaveBeenCalledWith('set_section_control', {
      section: 'controlDns',
      enabled: false
    })
    for (const [cmd] of vi.mocked(invokeCommand).mock.calls)
      expect(rust).toContain('::' + cmd + ',')
  })
  it('keeps rule order and numeric offsets', () => {
    expect(ruleLines('  1,MATCH,DIRECT\r\n \nDOMAIN,x,REJECT\n')).toEqual([
      '1,MATCH,DIRECT',
      'DOMAIN,x,REJECT'
    ])
  })
  it('routes enabled sidebar cards', () => {
    for (const card of availableCards) expect(routes).toContain("'" + getSiderCardRoute(card) + "'")
  })
})
