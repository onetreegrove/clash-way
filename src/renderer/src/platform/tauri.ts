import { emit, listen, type UnlistenFn } from '@tauri-apps/api/event'
import { Channel, invoke } from '@tauri-apps/api/core'

export type EventHandler<T> = (payload: T) => void

export function invokeCommand<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  return invoke<T>(command, args)
}

export function progressChannel<T>(handler: EventHandler<T>): Channel<T> {
  const channel = new Channel<T>()
  channel.onmessage = handler
  return channel
}

export async function listenToEvent<T>(
  event: string,
  handler: EventHandler<T>
): Promise<UnlistenFn> {
  return listen<T>(event, ({ payload }) => handler(payload))
}

export function manageListenerRegistration(
  registration: Promise<UnlistenFn>,
  event: string
): UnlistenFn {
  let disposed = false
  let unlisten: UnlistenFn | undefined

  void registration.then(
    (cleanup) => {
      if (disposed) {
        cleanup()
      } else {
        unlisten = cleanup
      }
    },
    (error: unknown) => {
      console.error(`[Tauri] failed to register listener for ${event}`, error)
    }
  )

  return () => {
    disposed = true
    unlisten?.()
  }
}

export function emitEvent<T>(event: string, payload: T): Promise<void> {
  return emit(event, payload)
}
