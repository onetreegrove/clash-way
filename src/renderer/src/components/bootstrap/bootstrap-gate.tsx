import { useEffect, useState, type ReactNode } from 'react'
import { getAppInfo } from '@renderer/platform/app-info'

interface BootstrapGateProps {
  children: ReactNode
}

export default function BootstrapGate({ children }: BootstrapGateProps): ReactNode {
  const [ready, setReady] = useState(false)

  useEffect(() => {
    let active = true

    void getAppInfo()
      .then(() => {
        if (active) {
          setReady(true)
        }
      })
      .catch(() => undefined)

    return () => {
      active = false
    }
  }, [])

  return ready ? children : null
}
