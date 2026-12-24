// Use a fixed worker pool so a large filtered list cannot flood the controller.
export async function runMihomoBatch(
  targets: readonly string[],
  concurrency: number,
  action: (target: string) => Promise<void>,
  signal?: AbortSignal
): Promise<{ failed: number; firstError?: unknown }> {
  let next = 0
  let failed = 0
  let firstError: unknown
  const worker = async (): Promise<void> => {
    while (!signal?.aborted && next < targets.length) {
      const target = targets[next++]
      try {
        await action(target)
      } catch (error) {
        if (failed === 0) firstError = error
        failed++
      }
    }
  }
  const limit = Math.min(targets.length, Math.max(1, Math.floor(concurrency) || 1))
  await Promise.all(Array.from({ length: limit }, worker))
  return { failed, firstError }
}
