import { render, screen } from '@testing-library/react'
import { useEffect } from 'react'
import { expect, it } from 'vitest'
import { toast, ToastProvider } from './toast'

it('shows recovery errors raised by a child during startup', () => {
  function Startup(): null {
    useEffect(() => {
      toast.detailedError('Mixed port 7890 is occupied')
    }, [])
    return null
  }

  render(
    <ToastProvider>
      <Startup />
    </ToastProvider>
  )
  expect(screen.getByText('Mixed port 7890 is occupied')).toBeInTheDocument()
})
