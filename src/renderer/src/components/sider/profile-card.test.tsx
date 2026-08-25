import { render, screen } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'

const addProfileItem = vi.fn()

vi.mock('@heroui/react', () => ({
  Button: ({ children, ...props }: React.ButtonHTMLAttributes<HTMLButtonElement>) => (
    <button {...props}>{children}</button>
  ),
  Card: ({ children }: React.PropsWithChildren) => <section>{children}</section>,
  CardBody: ({ children }: React.PropsWithChildren) => <div>{children}</div>,
  CardFooter: ({ children }: React.PropsWithChildren) => <footer>{children}</footer>,
  Chip: ({ children }: React.PropsWithChildren) => <span>{children}</span>,
  Progress: () => <div />,
  Tooltip: ({ children }: React.PropsWithChildren) => <>{children}</>
}))

vi.mock('@dnd-kit/sortable', () => ({
  useSortable: () => ({
    attributes: {},
    listeners: {},
    setNodeRef: vi.fn(),
    transform: null,
    transition: undefined,
    isDragging: false
  })
}))

vi.mock('@dnd-kit/utilities', () => ({ CSS: { Transform: { toString: () => '' } } }))

vi.mock('react-router-dom', () => ({
  useLocation: () => ({ pathname: '/' }),
  useNavigate: () => vi.fn()
}))

vi.mock('react-i18next', async (importOriginal) => ({
  ...(await importOriginal<typeof import('react-i18next')>()),
  useTranslation: () => ({ t: (key: string) => key })
}))

vi.mock('@renderer/hooks/use-app-config', () => ({
  useAppConfig: () => ({ appConfig: {}, patchAppConfig: vi.fn() })
}))

vi.mock('@renderer/hooks/use-profile-config', () => ({
  useProfileConfig: () => ({
    addProfileItem,
    profileConfig: {
      current: 'remote',
      items: [{ id: 'remote', name: 'Remote', type: 'remote', updated: Date.now() }]
    }
  })
}))

vi.mock('./config-viewer', () => ({ default: () => <div>runtime-config</div> }))
vi.mock('react-icons/cg', () => ({ CgLoadbarDoc: () => <span>runtime-icon</span> }))
vi.mock('react-icons/ti', () => ({ TiFolder: () => <span>folder-icon</span> }))

import ProfileCard from './profile-card'

describe('ProfileCard', () => {
  it('keeps migrated remote profiles read-only until remote refresh is implemented', () => {
    render(<ProfileCard />)

    expect(screen.getAllByRole('button')).toHaveLength(1)
    expect(addProfileItem).not.toHaveBeenCalled()
  })
})
