import React from 'react'
import './i18n'
import ReactDOM from 'react-dom/client'
import { HeroUIProvider } from '@heroui/react'
import '@renderer/assets/floating.css'
import BootstrapGate from './components/bootstrap/bootstrap-gate'
import FloatingBootstrap from './components/bootstrap/floating-bootstrap'

ReactDOM.createRoot(document.getElementById('root') as HTMLElement).render(
  <React.StrictMode>
    <HeroUIProvider>
      <BootstrapGate>
        <FloatingBootstrap />
      </BootstrapGate>
    </HeroUIProvider>
  </React.StrictMode>
)
