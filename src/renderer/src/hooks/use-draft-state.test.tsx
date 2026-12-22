import { act, renderHook } from '@testing-library/react'
import { describe, expect, it } from 'vitest'
import { useDraftState } from './use-draft-state'

describe('useDraftState', () => {
  it('preserves local edits across renders and replaces them when the source changes', () => {
    const { result, rerender } = renderHook(
      ({ source }: { source: number }) => useDraftState(source, (value) => value),
      { initialProps: { source: 1 } }
    )
    const setter = result.current[1]
    act(() => setter((value) => value + 1))
    rerender({ source: 1 })
    expect(result.current[0]).toBe(2)
    rerender({ source: 3 })
    expect(result.current[0]).toBe(3)
    expect(result.current[1]).toBe(setter)
    rerender({ source: 1 })
    expect(result.current[0]).toBe(1)
  })

  it('accepts missing configuration without repeatedly recreating the default array', () => {
    const { result, rerender } = renderHook(() => useDraftState(undefined, () => [] as string[]))
    act(() => result.current[1](['local edit']))
    rerender()
    expect(result.current[0]).toEqual(['local edit'])
  })
})
