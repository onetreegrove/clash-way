export async function runRestartingConfigChange<T>(
  patch: T,
  persist: (patch: T) => Promise<unknown>,
  adoptByCore: () => Promise<unknown>,
  afterCoreAdopted?: () => Promise<unknown>
): Promise<void> {
  await persist(patch)
  await adoptByCore()
  await afterCoreAdopted?.()
}

export async function persistMixedPortEnabled(
  enabled: boolean,
  persist: (patch: { enableMixedPort: boolean }) => Promise<unknown>,
  reportError: (error: unknown) => Promise<unknown>
): Promise<void> {
  try {
    await persist({ enableMixedPort: enabled })
  } catch (error) {
    await reportError(error)
    throw error
  }
}

export async function runMixedPortToggle(
  enabled: boolean,
  configuredPort: number | undefined,
  systemProxyEnabled: boolean,
  persistEnabled: (enabled: boolean) => Promise<unknown>,
  applyRestartingChange: (
    patch: { 'mixed-port': number | undefined },
    afterCoreAdopted?: () => Promise<unknown>
  ) => Promise<unknown>,
  triggerSystemProxy: (enabled: boolean) => Promise<unknown>
): Promise<void> {
  await persistEnabled(enabled)
  await applyRestartingChange({ 'mixed-port': enabled ? configuredPort : 0 }, async () => {
    if (systemProxyEnabled) {
      await triggerSystemProxy(enabled)
    }
  })
}
