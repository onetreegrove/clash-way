import { useEffect, useRef } from 'react'
import { listenMihomoConnections } from '@renderer/platform/mihomo'
import { manageListenerRegistration } from '@renderer/platform/tauri'
import { db, type DataUsageLog } from '@renderer/utils/db'

const FLUSH_DELAY_MS = 5000
const RETENTION_MS = 30 * 24 * 60 * 60 * 1000

interface TrafficSnapshot {
  upload: number
  download: number
}

interface TrafficLoggerRun {
  id: number
  active: boolean
  enabledAt: number
  connectionLastData: Map<string, TrafficSnapshot>
  logBuffer: DataUsageLog[]
  flushTimeout: ReturnType<typeof setTimeout> | null
  lastTotals: TrafficSnapshot
}

export function useTrafficLogger(enabled = true): void {
  const activeRunRef = useRef<TrafficLoggerRun | null>(null)
  const nextRunIdRef = useRef(0)

  useEffect(() => {
    if (!enabled) {
      activeRunRef.current = null
      return
    }

    const run: TrafficLoggerRun = {
      id: ++nextRunIdRef.current,
      active: true,
      enabledAt: Date.now(),
      connectionLastData: new Map(),
      logBuffer: [],
      flushTimeout: null,
      lastTotals: { upload: 0, download: 0 }
    }
    activeRunRef.current = run

    const isCurrentRun = (): boolean => run.active && activeRunRef.current?.id === run.id

    const clearFlushTimer = (): void => {
      if (run.flushTimeout) {
        clearTimeout(run.flushTimeout)
        run.flushTimeout = null
      }
    }

    const resetCounters = (): void => {
      run.connectionLastData.clear()
      run.lastTotals = { upload: 0, download: 0 }
    }

    const takeBufferedLogs = (): DataUsageLog[] => {
      if (run.logBuffer.length === 0) return []
      return run.logBuffer.splice(0, run.logBuffer.length)
    }

    const scheduleFlush = (): void => {
      if (!isCurrentRun() || run.flushTimeout) return
      run.flushTimeout = setTimeout(() => {
        run.flushTimeout = null
        flushBufferedLogs()
      }, FLUSH_DELAY_MS)
    }

    const persistLogs = async (
      logs: DataUsageLog[],
      retryForCurrentRun: boolean
    ): Promise<void> => {
      if (logs.length === 0) return

      try {
        await db.addLogs(logs)
      } catch (error) {
        console.error('[TrafficLogger] flush failed', error)
        if (retryForCurrentRun && isCurrentRun()) {
          run.logBuffer.unshift(...logs)
          scheduleFlush()
        }
        return
      }

      try {
        await db.cleanup(Date.now() - RETENTION_MS)
      } catch (error) {
        console.error('[TrafficLogger] retention cleanup failed', error)
      }
    }

    const flushBufferedLogs = (): void => {
      clearFlushTimer()
      const snapshot = takeBufferedLogs()
      void persistLogs(snapshot, true)
    }

    const shouldLogInitialSnapshot = (conn: IMihomoConnectionDetail): boolean => {
      const startAt = Date.parse(conn.start)
      return Number.isFinite(startAt) && startAt >= run.enabledAt
    }

    const handler = (info: IMihomoConnectionsInfo | null): void => {
      if (!isCurrentRun()) return

      if (!info) {
        flushBufferedLogs()
        resetCounters()
        return
      }

      const uploadTotal = info.uploadTotal || 0
      const downloadTotal = info.downloadTotal || 0

      if (uploadTotal < run.lastTotals.upload || downloadTotal < run.lastTotals.download) {
        flushBufferedLogs()
        run.connectionLastData.clear()
      }
      run.lastTotals = { upload: uploadTotal, download: downloadTotal }

      const connections = info.connections ?? []
      if (connections.length === 0) {
        run.connectionLastData.clear()
        return
      }

      const now = Date.now()
      let hasDeltas = false
      const activeConnectionIds = new Set<string>()

      for (const conn of connections) {
        activeConnectionIds.add(conn.id)

        const currentUpload = conn.upload || 0
        const currentDownload = conn.download || 0
        const last = run.connectionLastData.get(conn.id)

        run.connectionLastData.set(conn.id, {
          upload: currentUpload,
          download: currentDownload
        })

        const uploadDelta = last
          ? Math.max(0, currentUpload - last.upload)
          : shouldLogInitialSnapshot(conn)
            ? currentUpload
            : 0
        const downloadDelta = last
          ? Math.max(0, currentDownload - last.download)
          : shouldLogInitialSnapshot(conn)
            ? currentDownload
            : 0

        if (uploadDelta === 0 && downloadDelta === 0) continue

        hasDeltas = true
        run.logBuffer.push({
          timestamp: now,
          sourceIP: conn.metadata.sourceIP || 'Inner',
          host: conn.metadata.host || conn.metadata.destinationIP || 'Unknown',
          process: conn.metadata.process || 'Unknown',
          outbound: conn.chains?.[0] || 'DIRECT',
          upload: uploadDelta,
          download: downloadDelta
        })
      }

      for (const id of run.connectionLastData.keys()) {
        if (!activeConnectionIds.has(id)) {
          run.connectionLastData.delete(id)
        }
      }

      if (hasDeltas) scheduleFlush()
    }

    const disposeListener = manageListenerRegistration(
      listenMihomoConnections(handler),
      'mihomo://connections'
    )

    return (): void => {
      disposeListener()
      clearFlushTimer()
      const snapshot = takeBufferedLogs()
      run.active = false
      if (activeRunRef.current?.id === run.id) {
        activeRunRef.current = null
      }
      resetCounters()
      void persistLogs(snapshot, false)
    }
  }, [enabled])
}
