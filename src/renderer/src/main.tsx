import React from 'react'
import ReactDOM from 'react-dom/client'
import { HeroUIProvider } from '@heroui/react'
import '@renderer/assets/main.css'
import 'flag-icons/css/flag-icons.min.css'
import BootstrapGate from './components/bootstrap/bootstrap-gate'
import MainBootstrap from './components/bootstrap/main-bootstrap'
import './i18n'

ReactDOM.createRoot(document.getElementById('root') as HTMLElement).render(
  <React.StrictMode>
    <HeroUIProvider>
      <BootstrapGate>
        <MainBootstrap />
      </BootstrapGate>
    </HeroUIProvider>
  </React.StrictMode>
)
