export function shouldApplyPausableMihomoPayload<T>(payload: T | null, paused: boolean): boolean {
  return payload === null || !paused
}
