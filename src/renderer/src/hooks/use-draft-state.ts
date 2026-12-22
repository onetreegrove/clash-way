import { useCallback, useState, type Dispatch, type SetStateAction } from 'react'

// Keep local edits until their persisted source changes, without an effect render.
export function useDraftState<S, T>(
  source: S,
  initialize: (source: S) => T
): [T, Dispatch<SetStateAction<T>>] {
  const [draft, setDraft] = useState(() => ({ source, value: initialize(source) }))
  if (!Object.is(draft.source, source)) {
    setDraft({ source, value: initialize(source) })
  }
  const setValue = useCallback<Dispatch<SetStateAction<T>>>((action) => {
    setDraft((current) => ({
      ...current,
      value: typeof action === 'function' ? (action as (previous: T) => T)(current.value) : action
    }))
  }, [])
  return [draft.value, setValue]
}
