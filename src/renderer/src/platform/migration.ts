import { invokeCommand, listenToEvent, type EventHandler } from '@renderer/platform/tauri'

export type MigrationStatus = 'not_started' | 'running' | 'completed' | 'failed'
export type MigrationDecision = 'pending' | 'no_source' | 'skipped'

export interface LegacyMigrationState {
  status: MigrationStatus
  decision: MigrationDecision
  source?: string | null
  errors?: { code: string; message: string; retryable: boolean }[]
  retryable?: boolean
}

export const getLegacyMigrationState = (): Promise<LegacyMigrationState> =>
  invokeCommand('get_legacy_migration_state')
export const discoverLegacyData = (): Promise<string[]> => invokeCommand('discover_legacy_data')
export const runLegacyMigration = (source: string): Promise<LegacyMigrationState> =>
  invokeCommand('run_legacy_migration', { source })
export const skipLegacyMigration = (): Promise<LegacyMigrationState> =>
  invokeCommand('skip_legacy_migration')

export function listenLegacyMigrationState(
  handler: EventHandler<LegacyMigrationState>
): Promise<() => void> {
  return listenToEvent('migration://state-changed', handler)
}
