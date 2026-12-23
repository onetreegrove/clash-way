import rust from '../../../../src-tauri/src/lib.rs?raw'
import { describe, expect, it, vi } from 'vitest'

const { invokeCommand } = vi.hoisted(() => ({ invokeCommand: vi.fn().mockResolvedValue({}) }))
vi.mock('./tauri', () => ({ invokeCommand, listenToEvent: vi.fn() }))

import { saveSystemProxySettings } from './system-proxy'
import * as desktop from './desktop'
import * as core from './core'
import * as migration from './migration'

describe('startup and desktop registration contract', () => {
  it('registers the commands actually invoked by the public wrappers', async () => {
    await saveSystemProxySettings({ enable: false, mode: 'manual' })
    await desktop.loginItem()
    await desktop.setWidgetPassthrough(false)
    await desktop.setWindowShortcut('')
    await desktop.setNativeTheme('system')
    await desktop.showMainWindow()
    await desktop.closeMainWindow()
    await desktop.showFloatingWindow()
    await desktop.closeFloatingWindow()
    await desktop.setAlwaysOnTop(true)
    await desktop.isAlwaysOnTop()
    await desktop.getRuntimeConfig()
    await desktop.getRuntimeConfigStr()
    await desktop.quitApp()
    await core.getCoreState()
    await core.startCore()
    await core.stopCore()
    await core.restartCore()
    await core.setOutboundMode('rule')
    await migration.getLegacyMigrationState()
    await migration.discoverLegacyData()
    await migration.runLegacyMigration('/legacy')
    await migration.skipLegacyMigration()

    const handler = rust.match(/tauri::generate_handler!\[([\s\S]*?)\]\)/)?.[1]
    expect(handler).toBeDefined()
    expect(handler).toMatch(/#\[cfg\(windows\)\]\s+windows::recover_windows_on_webview_ready/)
    expect(handler).toMatch(/#\[cfg\(windows\)\]\s+windows::tun::apply_windows_tun_settings/)
    expect(handler).toMatch(/#\[cfg\(windows\)\]\s+windows::tun::manage_windows_tun_service/)
    expect(handler).toMatch(/#\[cfg\(windows\)\]\s+windows::tun::get_tun_state/)
    expect(handler).toMatch(/#\[cfg\(windows\)\]\s+windows::tun::set_tun_enabled/)
    expect(handler).toMatch(/#\[cfg\(target_os = "macos"\)\]\s+tun::commands::set_tun_enabled/)
    const registered = new Set(
      Array.from((handler ?? '').matchAll(/::(\w+)\s*,?/g), (match) => match[1])
    )
    for (const [command] of invokeCommand.mock.calls) {
      expect(registered, `Rust must register ${command}`).toContain(command)
    }
    expect(invokeCommand).toHaveBeenCalledWith('set_always_on_top', { alwaysOnTop: true })
    expect(invokeCommand).toHaveBeenCalledWith('run_legacy_migration', { source: '/legacy' })
  })
})
