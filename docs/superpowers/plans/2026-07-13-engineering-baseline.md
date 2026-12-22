# Engineering Baseline Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Produce a buildable, testable macOS Tauri 2 baseline that opens distinct main and floating windows without Electron globals or automatically starting proxy services.

**Architecture:** Restore corrupted renderer files from the pinned Electron 1.9.6 reference before changing their runtime integration. Build the renderer from `src/renderer` with Vite multi-page output, introduce a typed Tauri bridge with one health command, and use a reusable bootstrap gate until the configuration domain is migrated in the next phase. Upgrade all Tauri packages to stable 2.x and keep the Rust host idle except for the health command and window setup.

**Tech Stack:** React 19, TypeScript 5.9, Vite 7, Vitest 4, Tauri 2.11, Rust 2021, Tokio, macOS 13+.

---

## Target File Structure

| Path | Responsibility |
|---|---|
| `vite.config.ts` | Multi-page renderer build rooted at `src/renderer`, aliases, Tailwind, Monaco workers, and Vitest configuration. |
| `src/renderer/src/platform/tauri.ts` | Typed low-level wrappers around Tauri invoke, event listen, and event emit APIs. |
| `src/renderer/src/platform/app-info.ts` | The baseline `getAppInfo` command wrapper and its serializable type. |
| `src/renderer/src/components/bootstrap/bootstrap-gate.tsx` | Reusable asynchronous health gate for main and floating window entry points. |
| `src/renderer/src/components/bootstrap/main-bootstrap.tsx` | Main-window baseline surface. It will later host the existing provider tree after configuration commands exist. |
| `src/renderer/src/components/bootstrap/floating-bootstrap.tsx` | Floating-window baseline surface. It verifies the second HTML entry and transparent widget window. |
| `src/renderer/src/utils/ipc.ts` | Existing public IPC facade, converted from `window.electron` to the Tauri bridge without adding fake business responses. |
| `src-tauri/src/app_info.rs` | Pure app-info value construction plus the Tauri command. |
| `src-tauri/src/lib.rs` | Stable Tauri builder, command registration, window setup, and no automatic proxy-service startup. |
| `src-tauri/tauri.conf.json` | Stable build metadata, main and widget URLs, product version, and macOS-only window configuration. |
| `src-tauri/capabilities/default.json` | Window-scoped core permissions; no renderer shell execution permission during the baseline. |
| `src/renderer/src/test/setup.ts` | DOM assertions and cleanup for frontend tests. |
| `src/renderer/src/platform/*.test.ts` | Unit tests for bridge command and event behavior. |
| `src-tauri/src/app_info.rs` tests | Rust unit tests for app-info construction. |

The first phase intentionally does not render `App.tsx` or `FloatingApp.tsx` from the entry points. Those components make domain calls that have no corresponding Rust command yet. Rendering them with mocked configuration would conceal missing work and make the baseline unreliable. The provider tree returns in the configuration-domain phase once real persistent configuration commands exist.

### Task 1: Restore the Renderer Reference Baseline

**Files:**

- Modify: 27 corrupted files under `src/renderer/src/` listed below.
- Modify: `src/renderer/src/i18n.ts` after restoration to remove the Electron language callback.
- Test: `pnpm typecheck`.

- [ ] **Step 1: Record the current failure before restoring files**

Run:

```bash
pnpm typecheck
```

Expected: fail with parser errors beginning in `src/renderer/src/components/base/collapse-input.tsx` and `src/renderer/src/i18n.ts`.

- [ ] **Step 2: Restore only files proven to be mapped to the wrong Electron source file**

Run this exact command from the repository root. It copies each file from the Electron 1.9.6 reference at the same relative path. Do not copy the full renderer directory because root-specific branding and Tauri files must remain intact.

```bash
for file in \
  src/renderer/src/assets/floating.css \
  src/renderer/src/components/base/base-editor.tsx \
  src/renderer/src/components/base/base-setting-card.tsx \
  src/renderer/src/components/base/base-setting-item.tsx \
  src/renderer/src/components/base/collapse-input.tsx \
  src/renderer/src/components/base/mihomo-icon.tsx \
  src/renderer/src/components/base/toast.tsx \
  src/renderer/src/components/profiles/profile-item.tsx \
  src/renderer/src/components/resources/proxy-provider.tsx \
  src/renderer/src/components/rules/rule-item.tsx \
  src/renderer/src/components/sider/conn-card.tsx \
  src/renderer/src/components/sider/log-card.tsx \
  src/renderer/src/components/sider/mihomo-core-card.tsx \
  src/renderer/src/components/sider/usage-card.tsx \
  src/renderer/src/hooks/create-config-context.tsx \
  src/renderer/src/hooks/use-traffic-logger.ts \
  src/renderer/src/i18n.ts \
  src/renderer/src/pages/dns.tsx \
  src/renderer/src/pages/logs.tsx \
  src/renderer/src/pages/mihomo.tsx \
  src/renderer/src/pages/network.tsx \
  src/renderer/src/pages/override.tsx \
  src/renderer/src/pages/profiles.tsx \
  src/renderer/src/utils/db.ts \
  src/renderer/src/utils/debounce.ts \
  src/renderer/src/utils/icon-cache.ts \
  src/renderer/src/components/base/border-switch.css
do
  cp "clash-party/$file" "$file"
done
```

The list comes from a checksum comparison that found each destination byte-identical to a *different* source file. Examples include `floating.css` containing `base-setting-card.tsx`, `i18n.ts` containing `use-rules.tsx`, and `pages/profiles.tsx` containing `pages/override.tsx`.

- [ ] **Step 3: Keep i18n initialization local until application configuration exists**

Replace the restored Electron language callback in `src/renderer/src/i18n.ts` with this complete module. It preserves the shared translation initialization and avoids a language command before the configuration domain is implemented.

```ts
import { initReactI18next } from 'react-i18next';
import i18n, { initI18n } from '../../shared/i18n';

i18n.use(initReactI18next);

void initI18n({ lng: 'zh-CN' });

export default i18n;
```

- [ ] **Step 4: Verify the restored source is syntactically valid**

Run:

```bash
pnpm typecheck
```

Expected: parsing errors from the two corrupted files are gone. The command may still fail for Electron imports, `window.electron`, and lint configuration issues; record the first complete error list because Tasks 2 through 5 remove those categories.

- [ ] **Step 5: Commit checkpoint**

The repository policy sets `auto_commit: false`. Do not stage or commit. Print exactly:

```text
Skipping git operation (auto_commit: false).
```

### Task 2: Establish the Frontend Toolchain and Multi-Page Build

**Files:**

- Create: `vite.config.ts`.
- Create: `src/renderer/src/test/setup.ts`.
- Modify: `package.json`.
- Modify: `pnpm-lock.yaml` through `pnpm install`.
- Modify: `eslint.config.cjs`.
- Modify: `tsconfig.web.json`.
- Test: `src/renderer/src/platform/tauri.test.ts` after Task 4; `pnpm lint:check`; `pnpm build`.

- [ ] **Step 1: Add the test that requires a real Vitest environment**

Create `src/renderer/src/platform/tauri.test.ts` with this test. It is expected to fail until Task 4 creates the bridge module and Task 2 configures Vitest.

```ts
import { describe, expect, it, vi } from 'vitest';

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn()
}));

import { invokeCommand } from './tauri';
import { invoke } from '@tauri-apps/api/core';

describe('invokeCommand', () => {
  it('forwards the command name and argument object to Tauri', async () => {
    vi.mocked(invoke).mockResolvedValueOnce({ version: '1.9.6', platform: 'darwin' });

    await expect(invokeCommand('get_app_info')).resolves.toEqual({
      version: '1.9.6',
      platform: 'darwin'
    });

    expect(invoke).toHaveBeenCalledWith('get_app_info', undefined);
  });
});
```

- [ ] **Step 2: Install the stable Tauri frontend API and test dependencies**

Run:

```bash
pnpm add @tauri-apps/api@2.11.1
pnpm add -D @tauri-apps/cli@2.11.4 vitest@4.1.10 @testing-library/react@16.3.2 @testing-library/jest-dom@6.9.1 jsdom@29.1.1 globals@17.7.0
pnpm install
```

Expected: `package.json` and `pnpm-lock.yaml` include only the declared additions. Do not add Electron or Electron-toolkit packages to make the old bridge compile.

- [ ] **Step 3: Replace the Electron-specific ESLint configuration**

Replace `eslint.config.cjs` with this configuration. It uses packages already declared in `package.json`, adds browser globals, and does not load `@electron-toolkit/eslint-config-ts`.

```js
const js = require('@eslint/js');
const globals = require('globals');
const importPlugin = require('eslint-plugin-import');
const react = require('eslint-plugin-react');
const reactHooks = require('eslint-plugin-react-hooks');
const tseslint = require('@typescript-eslint/eslint-plugin');
const tsParser = require('@typescript-eslint/parser');

module.exports = [
  {
    ignores: [
      'clash-party/**',
      '.agent/**',
      '**/node_modules/**',
      '**/dist/**',
      '**/out/**',
      '**/target/**',
      '**/src/native/**'
    ]
  },
  js.configs.recommended,
  {
    files: ['**/*.{ts,tsx}'],
    languageOptions: {
      parser: tsParser,
      parserOptions: {
        ecmaVersion: 'latest',
        sourceType: 'module',
        ecmaFeatures: { jsx: true }
      },
      globals: globals.browser
    },
    plugins: {
      '@typescript-eslint': tseslint,
      import: importPlugin,
      react,
      'react-hooks': reactHooks
    },
    settings: { react: { version: 'detect' } },
    rules: {
      ...react.configs.recommended.rules,
      ...react.configs['jsx-runtime'].rules,
      ...reactHooks.configs.recommended.rules,
      '@typescript-eslint/no-unused-vars': ['error', { argsIgnorePattern: '^_', varsIgnorePattern: '^_' }],
      '@typescript-eslint/no-explicit-any': 'warn',
      '@typescript-eslint/no-non-null-assertion': 'warn',
      'import/no-duplicates': 'warn',
      'no-console': ['warn', { allow: ['warn', 'error'] }],
      eqeqeq: ['error', 'always', { null: 'ignore' }]
    }
  },
  {
    files: ['vite.config.ts', '**/*.test.ts', '**/*.test.tsx'],
    languageOptions: { globals: { ...globals.browser, ...globals.node } }
  },
  {
    files: ['**/*.{js,cjs,mjs}'],
    languageOptions: { globals: globals.node }
  }
];
```

- [ ] **Step 4: Configure Vite, both HTML entries, aliases, Tailwind, Monaco workers, and Vitest**

Create `vite.config.ts` exactly as follows. The `root` setting makes `/src/main.tsx` resolve to `src/renderer/src/main.tsx`; `outDir` matches `src-tauri/tauri.conf.json`'s `../dist` frontend path.

```ts
import { resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import react from '@vitejs/plugin-react';
import tailwindcss from '@tailwindcss/vite';
import { defineConfig } from 'vite';
import monacoEditorPluginModule from 'vite-plugin-monaco-editor';

const isObjectWithDefaultFunction = (
  module: unknown
): module is { default: typeof monacoEditorPluginModule } =>
  module != null &&
  typeof module === 'object' &&
  'default' in module &&
  typeof module.default === 'function';

const monacoEditorPlugin = isObjectWithDefaultFunction(monacoEditorPluginModule)
  ? monacoEditorPluginModule.default
  : monacoEditorPluginModule;

const projectRoot = fileURLToPath(new URL('.', import.meta.url));

export default defineConfig({
  root: 'src/renderer',
  plugins: [
    react(),
    tailwindcss(),
    monacoEditorPlugin({
      languageWorkers: ['editorWorkerService', 'typescript', 'css'],
      customDistPath: (_root, outDir) => `${outDir}/monacoeditorwork`,
      customWorkers: [{ label: 'yaml', entry: 'monaco-yaml/yaml.worker' }]
    })
  ],
  resolve: {
    alias: {
      '@renderer': resolve(projectRoot, 'src/renderer/src')
    }
  },
  build: {
    outDir: resolve(projectRoot, 'dist'),
    emptyOutDir: true,
    rollupOptions: {
      input: {
        index: resolve(projectRoot, 'src/renderer/index.html'),
        floating: resolve(projectRoot, 'src/renderer/floating.html')
      }
    }
  },
  test: {
    environment: 'jsdom',
    globals: true,
    setupFiles: './src/test/setup.ts',
    clearMocks: true
  }
});
```

Create `src/renderer/src/test/setup.ts`:

```ts
import '@testing-library/jest-dom/vitest';
import { afterEach } from 'vitest';
import { cleanup } from '@testing-library/react';

afterEach(() => {
  cleanup();
});
```

- [ ] **Step 5: Make TypeScript resolve Vite config and Vitest globals**

Replace `tsconfig.web.json` with:

```json
{
  "compilerOptions": {
    "target": "ES2022",
    "useDefineForClassFields": true,
    "lib": ["DOM", "DOM.Iterable", "ES2022"],
    "module": "ESNext",
    "skipLibCheck": true,
    "moduleResolution": "bundler",
    "allowImportingTsExtensions": true,
    "resolveJsonModule": true,
    "isolatedModules": true,
    "noEmit": true,
    "jsx": "react-jsx",
    "strict": true,
    "noUnusedLocals": true,
    "noUnusedParameters": true,
    "noFallthroughCasesInSwitch": true,
    "types": ["vite/client", "vitest/globals"],
    "paths": {
      "@renderer/*": ["./src/renderer/src/*"]
    }
  },
  "include": ["src/renderer/**/*", "src/shared/**/*", "vite.config.ts"]
}
```

Add a `test` script and a non-mutating aggregate check to `package.json`:

```json
{
  "scripts": {
    "test": "vitest run",
    "check": "pnpm lint:check && pnpm typecheck && pnpm test && pnpm build"
  }
}
```

Keep existing scripts. Do not add `--fix` to the aggregate check.

- [ ] **Step 6: Verify the tooling failure is now isolated to the missing bridge**

Run:

```bash
pnpm lint:check
pnpm test -- src/renderer/src/platform/tauri.test.ts
pnpm build
```

Expected: ESLint loads without the Electron-toolkit module error; the bridge test fails because `./tauri` does not exist; Vite resolves both HTML inputs rather than reporting a missing root `index.html`.

- [ ] **Step 7: Commit checkpoint**

The repository policy sets `auto_commit: false`. Do not stage or commit. Print exactly:

```text
Skipping git operation (auto_commit: false).
```

### Task 3: Upgrade the Rust Host to Stable Tauri and Add an App-Info Command

**Files:**

- Create: `src-tauri/src/app_info.rs`.
- Modify: `src-tauri/Cargo.toml`.
- Modify: `src-tauri/Cargo.lock` through `cargo update`.
- Modify: `src-tauri/src/lib.rs`.
- Modify: `src-tauri/tauri.conf.json`.
- Modify: `src-tauri/capabilities/default.json`.
- Test: unit tests in `src-tauri/src/app_info.rs`; `cargo test`.

- [ ] **Step 1: Add the failing Rust unit test for serializable app metadata**

Create `src-tauri/src/app_info.rs` with the test first:

```rust
#[cfg(test)]
mod tests {
    use super::AppInfo;

    #[test]
    fn app_info_uses_the_supplied_version_and_macos_platform() {
        assert_eq!(
            AppInfo::new("1.9.6"),
            AppInfo {
                version: "1.9.6".to_string(),
                platform: "darwin".to_string(),
            }
        );
    }
}
```

Run:

```bash
cargo test app_info_uses_the_supplied_version_and_macos_platform
```

Expected: fail because module `app_info` and type `AppInfo` do not exist.

- [ ] **Step 2: Upgrade all Tauri Rust crates to stable compatible versions**

In `src-tauri/Cargo.toml`, replace the Tauri-related entries with:

```toml
[build-dependencies]
tauri-build = "2.11.1"

[dependencies]
tauri = { version = "2.11.5", features = ["tray-icon"] }
tauri-plugin-shell = "2.3.5"
tauri-plugin-autostart = "2.5.1"
tauri-plugin-log = "2.8.0"
```

Also change the package metadata to keep all build versions aligned:

```toml
[package]
version = "1.9.6"
description = "Clash Way"
authors = ["mihomo-party-org"]
```

Keep all other non-Tauri dependencies unchanged in this task. Then run:

```bash
cd src-tauri
cargo update
```

- [ ] **Step 3: Implement the app-info value and command**

Replace `src-tauri/src/app_info.rs` with this complete implementation, retaining the test from Step 1.

```rust
use serde::Serialize;
use tauri::AppHandle;
use tauri::Manager;

#[derive(Debug, PartialEq, Serialize)]
pub struct AppInfo {
    pub version: String,
    pub platform: String,
}

impl AppInfo {
    pub fn new(version: impl Into<String>) -> Self {
        Self {
            version: version.into(),
            platform: "darwin".to_string(),
        }
    }
}

#[tauri::command]
pub fn get_app_info(app: AppHandle) -> AppInfo {
    AppInfo::new(app.package_info().version.to_string())
}

#[cfg(test)]
mod tests {
    use super::AppInfo;

    #[test]
    fn app_info_uses_the_supplied_version_and_macos_platform() {
        assert_eq!(
            AppInfo::new("1.9.6"),
            AppInfo {
                version: "1.9.6".to_string(),
                platform: "darwin".to_string(),
            }
        );
    }
}
```

- [ ] **Step 4: Register only the safe baseline host behavior**

In `src-tauri/src/lib.rs` add `mod app_info;` and include `app_info::get_app_info` in `tauri::generate_handler![]`. Retain the existing command implementations so they can be migrated in their owning phases, but remove both startup side effects from `.setup(...)`:

```rust
if let Err(e) = core::start_mihomo_core(app.handle()) {
    log::error!("Failed to auto-start Mihomo core sidecar: {}", e);
}

let state_clone = pac_state.clone();
tauri::async_runtime::spawn(async move {
    // PAC startup block
});
```

The resulting setup closure contains only development logging registration and
`sys::setup_floating_window(app.handle());`. Add this comment immediately before the setup
closure:

```rust
// Core and PAC startup require validated persistent configuration and are enabled in later domains.
```

- [ ] **Step 5: Align product metadata and the widget page**

Update `src-tauri/tauri.conf.json` so the `version` is `1.9.6` and the widget definition includes:

```json
"url": "floating.html"
```

Replace `src-tauri/capabilities/default.json` permissions with:

```json
"permissions": ["core:default"]
```

The sidecar shell permission is not granted to a renderer window. Rust-managed sidecars are
introduced with their owning domains and do not require this broad frontend permission.

- [ ] **Step 6: Verify stable Rust behavior**

Run from `src-tauri`:

```bash
cargo fmt --check
cargo test
```

Expected: formatting is clean and all existing tests plus `app_info_uses_the_supplied_version_and_macos_platform` pass. If `cargo clippy` is missing from the current Rust toolchain, install it once with `rustup component add clippy`, then run:

```bash
cargo clippy --all-targets --all-features -- -D warnings
```

Expected: exit code 0.

- [ ] **Step 7: Commit checkpoint**

The repository policy sets `auto_commit: false`. Do not stage or commit. Print exactly:

```text
Skipping git operation (auto_commit: false).
```

### Task 4: Build the Typed Tauri Bridge

**Files:**

- Create: `src/renderer/src/platform/tauri.ts`.
- Create: `src/renderer/src/platform/app-info.ts`.
- Create: `src/renderer/src/platform/app-info.test.ts`.
- Modify: `src/renderer/src/utils/ipc.ts`.
- Test: `src/renderer/src/platform/tauri.test.ts`; `src/renderer/src/platform/app-info.test.ts`.

- [ ] **Step 1: Add the failing app-info wrapper test**

Create `src/renderer/src/platform/app-info.test.ts`:

```ts
import { describe, expect, it, vi } from 'vitest';

vi.mock('./tauri', () => ({
  invokeCommand: vi.fn()
}));

import { getAppInfo } from './app-info';
import { invokeCommand } from './tauri';

describe('getAppInfo', () => {
  it('uses the Rust get_app_info command', async () => {
    vi.mocked(invokeCommand).mockResolvedValueOnce({ version: '1.9.6', platform: 'darwin' });

    await expect(getAppInfo()).resolves.toEqual({ version: '1.9.6', platform: 'darwin' });
    expect(invokeCommand).toHaveBeenCalledWith('get_app_info');
  });
});
```

Run:

```bash
pnpm test -- src/renderer/src/platform/app-info.test.ts
```

Expected: fail because `./app-info` does not exist.

- [ ] **Step 2: Implement command and event adapters**

Create `src/renderer/src/platform/tauri.ts`:

```ts
import { emit, listen, type UnlistenFn } from '@tauri-apps/api/event';
import { invoke } from '@tauri-apps/api/core';

export type EventHandler<T> = (payload: T) => void;

export function invokeCommand<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  return invoke<T>(command, args);
}

export async function listenToEvent<T>(event: string, handler: EventHandler<T>): Promise<UnlistenFn> {
  return listen<T>(event, ({ payload }) => handler(payload));
}

export function emitEvent<T>(event: string, payload: T): Promise<void> {
  return emit(event, payload);
}
```

Create `src/renderer/src/platform/app-info.ts`:

```ts
import { invokeCommand } from './tauri';

export interface AppInfo {
  version: string;
  platform: 'darwin';
}

export function getAppInfo(): Promise<AppInfo> {
  return invokeCommand<AppInfo>('get_app_info');
}
```

- [ ] **Step 3: Convert the existing IPC facade to use the bridge rather than Electron**

At the top of `src/renderer/src/utils/ipc.ts`, remove:

```ts
import { TitleBarOverlayOptions } from 'electron';
```

Add:

```ts
import { emitEvent, invokeCommand, listenToEvent, type EventHandler } from '@renderer/platform/tauri';

export interface TitleBarOverlayOptions {
  height?: number;
  color?: string;
  symbolColor?: string;
}

export function invokeIpc<T>(channel: string, ...args: unknown[]): Promise<T> {
  const payload = args.length === 0 ? undefined : { args };
  return invokeCommand<T>(channel, payload);
}

export function emitIpc(channel: string, ...args: unknown[]): Promise<void> {
  const payload = args.length <= 1 ? args[0] : args;
  return emitEvent(channel, payload);
}

export function listenIpc<T>(channel: string, handler: EventHandler<T>): Promise<() => void> {
  return listenToEvent<T>(channel, handler);
}
```

Replace the private `invoke` implementation with:

```ts
async function invoke<T>(channel: string, ...args: unknown[]): Promise<T> {
  return invokeIpc<T>(channel, ...args);
}
```

Replace `updateTrayIconImmediate` with:

```ts
export function updateTrayIconImmediate(sysProxyEnabled: boolean, tunEnabled: boolean): void {
  void invokeIpc<void>('updateTrayIconImmediate', sysProxyEnabled, tunEnabled);
}
```

This preserves the current facade names while ensuring no runtime code accesses `window.electron`. Business command names remain unimplemented and must reject from Tauri; do not manufacture default responses.

- [ ] **Step 4: Run the bridge tests**

Run:

```bash
pnpm test -- src/renderer/src/platform/tauri.test.ts src/renderer/src/platform/app-info.test.ts
```

Expected: both tests pass. The `invokeCommand` test proves the command string and absent argument behavior; the `getAppInfo` test proves the typed wrapper selects the Rust command.

- [ ] **Step 5: Commit checkpoint**

The repository policy sets `auto_commit: false`. Do not stage or commit. Print exactly:

```text
Skipping git operation (auto_commit: false).
```

### Task 5: Remove Electron Globals and Use a Reusable Bootstrap Gate

**Files:**

- Create: `src/renderer/src/components/bootstrap/bootstrap-gate.tsx`.
- Create: `src/renderer/src/components/bootstrap/main-bootstrap.tsx`.
- Create: `src/renderer/src/components/bootstrap/floating-bootstrap.tsx`.
- Create: `src/renderer/src/components/bootstrap/bootstrap-gate.test.tsx`.
- Modify: `src/renderer/src/main.tsx`.
- Modify: `src/renderer/src/floating.tsx`.
- Modify: `src/renderer/src/App.tsx`.
- Modify: the 18 remaining renderer files reported by `rg -l "window\\.electron" src/renderer/src` after Tasks 1 and 4.
- Test: `src/renderer/src/components/bootstrap/bootstrap-gate.test.tsx`; static Electron-global scan; `pnpm typecheck`.

- [ ] **Step 1: Add a failing bootstrap-gate test**

Create `src/renderer/src/components/bootstrap/bootstrap-gate.test.tsx`:

```tsx
import { render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';

vi.mock('@renderer/platform/app-info', () => ({
  getAppInfo: vi.fn().mockResolvedValue({ version: '1.9.6', platform: 'darwin' })
}));

import BootstrapGate from './bootstrap-gate';

describe('BootstrapGate', () => {
  it('renders its children after the host responds', async () => {
    render(
      <BootstrapGate>
        <div>ready</div>
      </BootstrapGate>
    );

    expect(await screen.findByText('ready')).toBeInTheDocument();
  });
});
```

Run:

```bash
pnpm test -- src/renderer/src/components/bootstrap/bootstrap-gate.test.tsx
```

Expected: fail because `bootstrap-gate` does not exist.

- [ ] **Step 2: Implement the reusable health gate and baseline surfaces**

Create `src/renderer/src/components/bootstrap/bootstrap-gate.tsx`:

```tsx
import { type ReactNode, useEffect, useState } from 'react';
import { getAppInfo } from '@renderer/platform/app-info';

interface BootstrapGateProps {
  children: ReactNode;
}

const BootstrapGate: React.FC<BootstrapGateProps> = ({ children }) => {
  const [ready, setReady] = useState(false);

  useEffect(() => {
    let active = true;

    void getAppInfo().then(() => {
      if (active) setReady(true);
    });

    return () => {
      active = false;
    };
  }, []);

  return ready ? <>{children}</> : null;
};

export default BootstrapGate;
```

Create `src/renderer/src/components/bootstrap/main-bootstrap.tsx`:

```tsx
import MihomoIcon from '@renderer/components/base/mihomo-icon';

const MainBootstrap: React.FC = () => {
  return (
    <main className="flex h-screen items-center justify-center bg-background text-foreground">
      <div className="flex items-center gap-3">
        <MihomoIcon className="text-3xl" />
        <h1 className="text-xl font-semibold">Clash Way</h1>
      </div>
    </main>
  );
};

export default MainBootstrap;
```

Create `src/renderer/src/components/bootstrap/floating-bootstrap.tsx`:

```tsx
import MihomoIcon from '@renderer/components/base/mihomo-icon';

const FloatingBootstrap: React.FC = () => {
  return (
    <main className="flex h-screen items-center justify-center bg-transparent text-foreground">
      <MihomoIcon className="text-xl" />
    </main>
  );
};

export default FloatingBootstrap;
```

The components only confirm host readiness and preserve the product identity. Do not add fake configuration, proxy state, traffic, or explanatory migration UI.

- [ ] **Step 3: Point both entry points at the bootstrap gate**

Replace `src/renderer/src/main.tsx` with:

```tsx
import React from 'react';
import ReactDOM from 'react-dom/client';
import { HeroUIProvider } from '@heroui/react';
import BootstrapGate from '@renderer/components/bootstrap/bootstrap-gate';
import MainBootstrap from '@renderer/components/bootstrap/main-bootstrap';
import '@renderer/assets/main.css';
import 'flag-icons/css/flag-icons.min.css';

ReactDOM.createRoot(document.getElementById('root') as HTMLElement).render(
  <React.StrictMode>
    <HeroUIProvider>
      <BootstrapGate>
        <MainBootstrap />
      </BootstrapGate>
    </HeroUIProvider>
  </React.StrictMode>
);
```

Replace `src/renderer/src/floating.tsx` with:

```tsx
import React from 'react';
import ReactDOM from 'react-dom/client';
import { HeroUIProvider } from '@heroui/react';
import BootstrapGate from '@renderer/components/bootstrap/bootstrap-gate';
import FloatingBootstrap from '@renderer/components/bootstrap/floating-bootstrap';
import '@renderer/assets/floating.css';

ReactDOM.createRoot(document.getElementById('root') as HTMLElement).render(
  <React.StrictMode>
    <HeroUIProvider>
      <BootstrapGate>
        <FloatingBootstrap />
      </BootstrapGate>
    </HeroUIProvider>
  </React.StrictMode>
);
```

In `src/renderer/src/App.tsx`, remove the Electron import and replace `TitleBarOverlayOptions` with the type exported by `@renderer/utils/ipc`:

```ts
import { applyTheme, setNativeTheme, setTitleBarOverlay, type TitleBarOverlayOptions } from '@renderer/utils/ipc';
```

- [ ] **Step 4: Replace every direct Electron event or send call with bridge helpers**

First list the files:

```bash
rg -l 'window\.electron' src/renderer/src | sort
```

For every `useEffect` that currently has this form:

```ts
window.electron.ipcRenderer.on('event-name', handler);
return () => window.electron.ipcRenderer.removeListener('event-name', handler);
```

replace it with this cancellation-safe form, adjusting `Payload` to the existing handler payload type and removing Electron's unused first event parameter from the handler:

```ts
let unlisten: (() => void) | undefined;

void listenIpc<Payload>('event-name', handler).then((cleanup) => {
  unlisten = cleanup;
});

return () => {
  unlisten?.();
};
```

Import `listenIpc` from `@renderer/utils/ipc` in each such file. For example, `FloatingApp.tsx` becomes:

```ts
const handleTraffic = useCallback((info: IMihomoTrafficInfo) => {
  setUpload(info.up);
  setDownload(info.down);
}, []);

useEffect(() => {
  let unlisten: (() => void) | undefined;

  void listenIpc<IMihomoTrafficInfo>('mihomo://traffic', handleTraffic).then((cleanup) => {
    unlisten = cleanup;
  });

  return () => {
    unlisten?.();
  };
}, [handleTraffic]);
```

Replace direct sends with `void emitIpc('event-name', ...args)` and direct invokes with
`invokeIpc<Result>('command-name', ...args)`. Import these helpers from `@renderer/utils/ipc`.
Do not retain Electron event names: map names to the stable namespace below.

| Existing name | Baseline replacement |
|---|---|
| `mihomoTraffic` | `mihomo://traffic` |
| `mihomoMemory` | `mihomo://memory` |
| `mihomoConnections` | `mihomo://connections` |
| `rulesUpdated` | `mihomo://rules-changed` |
| `groupsUpdated` | `mihomo://groups-changed` |
| `appConfigUpdated` | `config://app-changed` |
| `controledMihomoConfigUpdated` | `config://mihomo-changed` |
| `profileConfigUpdated` | `config://profiles-changed` |
| `updateDownloadProgress` | `updater://download-progress` |
| `updateTrayMenu` | `desktop://tray-refresh` |
| `updateFloatingWindow` | `desktop://floating-refresh` |

The direct usages are currently in:

```text
src/renderer/src/FloatingApp.tsx
src/renderer/src/components/base/base-setting-item.tsx
src/renderer/src/components/network/network-topology.tsx
src/renderer/src/components/settings/general-config.tsx
src/renderer/src/components/settings/local-backup-config.tsx
src/renderer/src/components/settings/shortcut-config.tsx
src/renderer/src/components/sider/log-card.tsx
src/renderer/src/components/sider/outbound-mode-switcher.tsx
src/renderer/src/components/sider/sysproxy-switcher.tsx
src/renderer/src/components/sider/tun-switcher.tsx
src/renderer/src/components/sider/usage-card.tsx
src/renderer/src/components/updater/updater-modal.tsx
src/renderer/src/hooks/use-controled-mihomo-config.tsx
src/renderer/src/hooks/use-groups.tsx
src/renderer/src/hooks/use-profile-config.tsx
src/renderer/src/hooks/use-rules.tsx
src/renderer/src/hooks/use-traffic-logger.ts
src/renderer/src/pages/connections.tsx
src/renderer/src/pages/logs.tsx
```

The components are not mounted by the baseline entry point, so their business commands are
not invoked during this phase. This task only removes the Electron global and normalizes
the future event contract.

- [ ] **Step 5: Verify the gate and Electron-global removal**

Run:

```bash
pnpm test -- src/renderer/src/components/bootstrap/bootstrap-gate.test.tsx
rg -n 'window\.electron|from .electron.|from "electron"' src/renderer/src
pnpm typecheck
```

Expected: the bootstrap test passes; `rg` prints no matches and exits with status 1; TypeScript no longer reports Electron module or `Window.electron` errors.

- [ ] **Step 6: Commit checkpoint**

The repository policy sets `auto_commit: false`. Do not stage or commit. Print exactly:

```text
Skipping git operation (auto_commit: false).
```

### Task 6: Verify Packaging, Windows, and Continuous Integration

**Files:**

- Modify: `.github/workflows/release.yml` only if its package-install or Tauri arguments conflict with the stable lockfile.
- Create: `.github/workflows/check.yml`.
- Test: frontend build, Rust checks, Tauri development launch, and both architecture checks.

- [ ] **Step 1: Add a CI workflow for the engineering baseline**

Create `.github/workflows/check.yml`:

```yaml
name: Check

on:
  pull_request:
  push:
    branches: [main]

jobs:
  check:
    runs-on: macos-14
    steps:
      - uses: actions/checkout@v4
      - uses: pnpm/action-setup@v3
        with:
          version: 10.27.0
      - uses: actions/setup-node@v4
        with:
          node-version: 20
          cache: pnpm
      - uses: dtolnay/rust-toolchain@stable
        with:
          components: clippy, rustfmt
          targets: aarch64-apple-darwin,x86_64-apple-darwin
      - uses: swatinem/rust-cache@v2
        with:
          workspaces: src-tauri
      - run: pnpm install --frozen-lockfile
      - run: pnpm check
      - run: cargo fmt --manifest-path src-tauri/Cargo.toml --check
      - run: cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets --all-features -- -D warnings
      - run: cargo test --manifest-path src-tauri/Cargo.toml
      - run: cargo check --manifest-path src-tauri/Cargo.toml --target aarch64-apple-darwin
      - run: cargo check --manifest-path src-tauri/Cargo.toml --target x86_64-apple-darwin
```

- [ ] **Step 2: Make the release workflow use the project package manager consistently**

In `.github/workflows/release.yml`, retain `pnpm/action-setup` and change any remaining
Tauri CLI invocation or package install command that uses `npm` to `pnpm`. The workflow must
run `pnpm install --frozen-lockfile` and call the local CLI with `pnpm tauri build --target
universal-apple-darwin`. Do not pass Apple signing or notarization secrets in this phase;
the user explicitly deferred them.

- [ ] **Step 3: Run the complete local baseline checks**

Run from the repository root:

```bash
pnpm check
cargo fmt --manifest-path src-tauri/Cargo.toml --check
cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets --all-features -- -D warnings
cargo test --manifest-path src-tauri/Cargo.toml
pnpm tauri dev
```

Expected:

- `pnpm check` exits 0.
- Rust formatting, clippy, and tests exit 0.
- The main window opens a Clash Way-branded bootstrap surface.
- The widget has the `floating.html` page, is transparent, and contains the icon-only surface.
- DevTools shows no `window.electron` reference error.
- Mihomo, PAC, system proxy, TUN, and Sub-Store do not start in this baseline.

Close the development application normally after inspecting both windows.

- [ ] **Step 4: Verify production packaging without release publication**

Run:

```bash
pnpm tauri build --bundles dmg
```

Expected: Tauri produces an unsigned macOS DMG under `src-tauri/target/release/bundle/dmg/`.
Do not publish the artifact and do not claim Gatekeeper compatibility without Developer ID
signing and notarization.

- [ ] **Step 5: Commit checkpoint**

The repository policy sets `auto_commit: false`. Do not stage or commit. Print exactly:

```text
Skipping git operation (auto_commit: false).
```

## Final Acceptance Checklist

- [ ] `pnpm lint:check` exits 0.
- [ ] `pnpm typecheck` exits 0.
- [ ] `pnpm test` exits 0.
- [ ] `pnpm build` creates `dist/index.html` and `dist/floating.html`.
- [ ] `cargo fmt --check` exits 0.
- [ ] `cargo clippy --all-targets --all-features -- -D warnings` exits 0.
- [ ] `cargo test` exits 0.
- [ ] `rg -n 'window\.electron|from .electron.|from "electron"' src/renderer/src` returns no match.
- [ ] Main and widget windows open through `pnpm tauri dev` without starting Mihomo, PAC, or Sub-Store.
- [ ] `pnpm tauri build --bundles dmg` emits an unsigned DMG.

## Scope Coverage Review

This plan covers only Phase 1 in the approved design: renderer integrity, Vite multi-page
build, stable Tauri dependencies, a type-safe baseline command/event bridge, both window
entry points, removal of direct Electron globals, and build verification. Configuration,
legacy data migration, Mihomo control, proxying, TUN, profiles, overrides, Sub-Store,
desktop behaviors, backup, and updater implementation remain in their later, separate
domain plans. No business command is stubbed or mocked in production code.
