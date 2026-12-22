import { Cron } from 'croner'
import { refreshProfileItem } from './profiles'

export function nextUpdate(interval: IProfileItem['interval'], from: number): number | undefined {
  const minutes = Number(interval)
  if (Number.isFinite(minutes) && minutes >= 1) return from + minutes * 60_000
  if (typeof interval !== 'string' || interval.trim().split(/\s+/).length !== 5) return
  try {
    return new Cron(interval.trim(), { paused: true }).nextRun(new Date(from))?.getTime()
  } catch {
    return
  }
}

// Check timestamps after wake as well as during normal operation. Never replay missed ticks.
export function scheduleProfiles(
  items: IProfileItem[],
  onError: (message: string) => void
): () => void {
  const scheduled = items
    .filter((item) => item.type === 'remote' && item.autoUpdate && !item.substore)
    .map((item) => ({ item, due: nextUpdate(item.interval, item.updated || Date.now()) }))
  if (!scheduled.length) return () => {}
  let active = true
  const check = (): void => {
    for (const entry of scheduled) {
      if (!entry.due || entry.due > Date.now()) continue
      const { item } = entry
      entry.due = nextUpdate(item.interval, Date.now())
      void refreshProfileItem(item.id).catch((error: unknown) => {
        if (active) onError(String(error))
      })
    }
  }
  const timer = window.setInterval(check, 10000)
  check()
  return () => {
    active = false
    window.clearInterval(timer)
  }
}
