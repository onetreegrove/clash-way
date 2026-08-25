import { listenToEvent, type EventHandler } from '@renderer/platform/tauri'

export type MigrationStatus = 'not_started' | 'running' | 'completed' | 'failed'
export type MigrationDecision = 'pending' | 'no_source'

export interface LegacyMigrationState {
  status: MigrationStatus
  decision: MigrationDecision
}

export function listenLegacyMigrationState(
  handler: EventHandler<LegacyMigrationState>
): Promise<() => void> {
  return listenToEvent('migration://state-changed', handler)
}
