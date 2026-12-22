# Clash Way macOS Full Migration Design

## 1. Objective

Migrate Clash Party / Mihomo Party 1.9.6 from Electron to Tauri 2 while preserving
the existing React UI, configuration formats, workflows, and user-visible behavior.
The resulting Clash Way application supports macOS 13 and later on Apple Silicon and
Intel Macs. Windows and Linux are outside the project scope.

The migration is complete when the Tauri application provides functional parity for
Mihomo lifecycle management, profiles, overrides, system proxy, PAC, TUN, monitoring,
Sub-Store, desktop integration, backup, restore, and application updates.

## 2. Scope

### 2.1 Included

- Main and floating-window React interfaces from Clash Party 1.9.6.
- Existing application, Mihomo, profile, override, theme, and backup formats.
- Mihomo sidecar lifecycle and Controller API integration.
- System HTTP/SOCKS proxy, PAC, and TUN operation on macOS.
- Profiles, subscription updates, YAML overrides, JavaScript overrides, rules, and tunnels.
- Realtime traffic, memory, log, connection, proxy, rule, and provider data.
- Full Sub-Store compatibility through a dedicated Node sidecar in the first release.
- Tray menus, shortcuts, autostart, deep links, single-instance behavior, and floating traffic UI.
- Local backup, WebDAV backup, GitHub Gist integration, and encrypted secrets.
- One-time migration from existing Clash Party / Mihomo Party data.
- GitHub Releases distribution and Tauri Updater packages.
- arm64, x86_64, and Universal macOS builds.

### 2.2 Excluded

- Windows and Linux support.
- A redesign of the current UI or interaction model.
- Reimplementing all of Sub-Store in Rust during the first migration release.
- Apple Developer ID signing and Apple notarization during the first release phase.
- A permanent setuid Mihomo helper.

## 3. Compatibility Baseline

The source of truth for behavior is the Electron application in `clash-party/` at version
1.9.6. The Tauri application should retain existing labels, page structure, shortcuts,
configuration semantics, profile ordering, override behavior, and backup contents unless
macOS or Tauri imposes a documented restriction.

The frontend may be changed where required to replace Electron APIs, but those changes
must not alter normal user workflows. New functionality and visual redesigns are separate
projects after parity is achieved.

## 4. Architecture

```text
React UI
  |
  +-- Typed Tauri bridge
  |     +-- invoke: request and response commands
  |     +-- listen: realtime and state-change events
  |
Rust host
  +-- config: application, Mihomo, profile, and override persistence
  +-- mihomo: sidecar lifecycle, REST API, and WebSocket streams
  +-- system: system proxy, PAC, TUN authorization, and autostart
  +-- subscription: download, scheduling, parsing, and config generation
  +-- substore: Node sidecar and frontend service lifecycle
  +-- backup: local backup, WebDAV, Gist, encryption, and data migration
  +-- desktop: tray, windows, shortcuts, themes, deep links, and lifecycle
  +-- updater: GitHub Releases metadata, download, verification, and install
```

Rust modules return structured command results or publish typed events. They do not
directly manipulate React state. React pages do not call raw Tauri `invoke` or `listen`;
all calls pass through a single bridge that preserves the existing `ipc.ts` public API
where practical.

Mihomo and Sub-Store use a shared sidecar-management abstraction for single-instance
enforcement, process ownership, log capture, health checks, bounded restart, and shutdown
cleanup. Node is retained only for Sub-Store and isolated JavaScript override execution.

## 5. Frontend Bridge

The current `window.electron` bridge is removed. The replacement bridge has two layers:

1. A low-level Tauri adapter that invokes commands, subscribes to events, normalizes errors,
   and removes listeners during React cleanup.
2. Domain wrappers that retain functions such as `getAppConfig`, `mihomoGroups`,
   `triggerSysProxy`, and `webdavBackup` so existing components require minimal changes.

Commands are grouped by domain rather than collected in one Rust file. Realtime event names
are stable and namespaced:

- `mihomo://traffic`
- `mihomo://memory`
- `mihomo://logs`
- `mihomo://connections`
- `mihomo://groups-changed`
- `mihomo://rules-changed`
- `config://app-changed`
- `config://mihomo-changed`
- `config://profiles-changed`
- `config://overrides-changed`
- `updater://download-progress`

Each event defines one serializable payload. Event payloads never use Electron's leading
event argument convention.

## 6. Storage and Configuration

New data is stored below the application support directory for `com.clash-way.app`:

```text
config/       application and controlled Mihomo configuration
profiles/     profile metadata and subscription contents
overrides/    YAML, JavaScript, and execution logs
themes/       imported and edited themes
logs/         application, Mihomo, Sub-Store, and migration logs
data/         traffic history, caches, schedules, and migration state
backups/      temporary and exported local backups
```

Existing JSON and YAML schemas remain unchanged when possible. Any incompatible storage
change introduces a `schemaVersion` and an explicit, tested migration. Reading a file does
not silently rewrite it.

Configuration writes use a temporary file in the destination directory, flush the file,
and atomically replace the destination. Profile or override changes generate a candidate
Mihomo configuration and validate it before replacing the active configuration. A failed
validation leaves the previous active configuration intact and returns the validation log.

## 7. Legacy Data Migration

On first launch, Clash Way searches known Clash Party and Mihomo Party application-support
locations. The migration process is opt-in when legacy data is found and follows these rules:

- The legacy directory is read-only.
- Files are copied into a temporary migration directory.
- Copied files are validated before they become active Clash Way data.
- The old directory is never moved, deleted, renamed, or overwritten.
- A failed migration can be retried after correcting the reported problem.
- A completed migration is not repeated unless the user explicitly requests it.

Migration state is stored as `not_started`, `running`, `completed`, or `failed`. The state
record includes the source directory, start and completion times, copied files, skipped
files, and structured errors. An interrupted `running` migration is treated as retryable on
the next launch.

## 8. Mihomo Integration

The Mihomo domain owns:

- Selecting the architecture-specific sidecar.
- Generating and validating runtime configuration.
- Normal and administrator-authorized startup.
- Stop, restart, hot reload, crash detection, and bounded recovery.
- Controller REST requests for version, proxies, groups, rules, providers, configuration,
  delays, connection closure, and upgrades.
- WebSocket streams for traffic, memory, logs, and connections.
- Reconnection with bounded exponential backoff and event fan-out to the frontend.

The normal core runs as a child process owned by Clash Way. TUN mode does not install a
permanent setuid helper. Enabling TUN presents a macOS administrator authorization prompt
and starts a privileged Mihomo process for that session. Disabling TUN stops the privileged
process and returns to the normal process when appropriate.

The application stores enough process state to detect stale sockets and processes after an
unclean shutdown, but it must not terminate unrelated Mihomo processes it does not own.

## 9. System Proxy, PAC, and TUN

Before changing system proxy settings, Clash Way records the current settings for each
active macOS network service. It restores those settings when the user disables proxying,
on a controlled application exit, and during recovery from a failed enable operation.

The system domain supports:

- HTTP/SOCKS proxy host, port, and bypass configuration.
- PAC hosting on loopback with dynamic-port fallback.
- PAC script editing and runtime SOCKS-port updates.
- Sleep and wake recovery.
- Network-service changes while the application is running.
- TUN configuration, DNS behavior, route exclusions, and administrator authorization.

The UI must distinguish application state from verified operating-system state. A toggle is
shown as enabled only after the requested system operation succeeds.

## 10. Profiles, Subscriptions, and Overrides

Profile behavior remains compatible with Electron 1.9.6, including URL import, local import,
authentication headers, custom user agents, update intervals, update timeouts, drag sorting,
current-profile selection, and encrypted profile content where currently supported.

Subscription scheduling runs in Rust and persists the next-run state. A downloaded profile
is validated before replacing the previous profile. Failed scheduled updates preserve the
last valid profile and write an actionable error.

YAML overrides execute in Rust. JavaScript overrides execute in an isolated Node sidecar
with a fixed request/response protocol. The sidecar receives only the configuration value
and override source, has an execution timeout and output-size limit, and cannot invoke Rust
commands or inherit application secrets. Script errors are stored in the existing override
log format.

## 11. Sub-Store

The first full-migration release bundles or installs a complete Node-compatible Sub-Store
sidecar rather than replacing Sub-Store with the current limited Rust filter implementation.
The Sub-Store domain provides:

- Architecture-compatible runtime selection.
- Backend and frontend service startup on loopback ports.
- Port allocation and collision recovery.
- Readiness and health checks before exposing the iframe.
- Log capture, bounded restart, manual update, and shutdown cleanup.
- Existing custom-backend mode and current iframe URL semantics.
- Existing synchronization, restore, and backup schedules.

Sub-Store cannot bind to non-loopback interfaces by default. Its lifecycle is independent
from Mihomo so failure of one service does not force the other to restart.

## 12. Desktop Integration

The desktop domain restores:

- A single application instance and focus-on-second-launch behavior.
- Main-window hide/show behavior consistent with the Electron application.
- Tray menu status, outbound-mode switching, system-proxy and TUN toggles, policy-group
  selection, and dynamic icon updates.
- The transparent floating traffic window with cross-Space visibility and configurable
  mouse passthrough.
- Global shortcuts with conflict reporting and replacement of old registrations.
- Autostart appropriate for macOS 13+.
- Theme loading, editing, and native light/dark appearance.
- Deep links and external URL handling.
- Sleep, wake, session termination, and controlled shutdown handling.

The main and floating windows receive separate Tauri capabilities. Neither window receives
shell execution access unless a specific workflow requires a narrowly scoped command.

## 13. Traffic History

Realtime connection events feed a bounded persistence queue. Traffic records retain the
existing source IP, host, outbound, and process views used by the current Traffic page.
Database writes occur outside the UI event path. Retention and aggregation prevent an
unbounded database, and clearing statistics is transactional.

The database schema has an explicit version and migration tests. A corrupt traffic database
must not prevent the proxy client from starting; it is isolated and can be rebuilt without
removing application configuration.

## 14. Backup and Restore

Backup contents remain compatible with the existing application where possible and include
configuration, profiles, overrides, themes, and required metadata. Runtime logs, caches,
sidecar binaries, and transient process state are excluded.

Local, WebDAV, and Gist operations share one archive-building and validation pipeline. A
restore extracts into a temporary directory, validates archive paths and schemas, creates a
rollback snapshot, and atomically activates the restored data. Network credentials and age
secret keys are redacted from logs.

## 15. Updates and Distribution

GitHub Releases is the release source and Tauri Updater is the application update mechanism.
Update artifacts are produced for Apple Silicon, Intel, and Universal macOS targets. The
first release phase does not require Developer ID signing or Apple notarization, so release
documentation must explain macOS Gatekeeper behavior.

Updater artifact signatures remain mandatory. Clash Way verifies update metadata and the
downloaded artifact before installation and never installs an unsigned updater payload.
Application version values in `package.json`, `Cargo.toml`, and `tauri.conf.json` are kept in
sync by one release command.

## 16. Error Handling and Recovery

Commands return a common error object containing a stable error code, user-facing message,
technical detail, and retryable flag. Secrets are removed before errors reach logs or UI.

Sidecar startup follows path validation, permission validation, port validation, config
validation, process spawn, and health check. Mihomo and Sub-Store use finite exponential
backoff and stop retrying after the configured attempt limit. The UI then presents logs and
a manual retry action.

Migration, update, backup restore, and configuration activation use temporary directories
or files and commit only after complete validation. Failed operations preserve the last
known-good state.

## 17. Testing and Acceptance

### 17.1 Automated tests

- Rust unit tests cover configuration merging, profile parsing, PAC generation, migration,
  archive validation, encryption, scheduling, and error mapping.
- Rust integration tests use fake Mihomo and Sub-Store executables to test startup, health
  checks, streaming, crashes, bounded restart, and shutdown cleanup.
- Frontend tests cover the Tauri bridge, configuration contexts, event cleanup, and critical
  page interactions.
- Contract tests verify that every exported frontend bridge function maps to a registered
  command and every event payload matches its frontend type.
- End-to-end tests cover profile import, core startup, proxy selection, system proxy enable,
  traffic reception, disable, and operating-system proxy restoration.
- Migration tests use representative data fixtures from Electron 1.9.6 and verify that the
  source fixture remains byte-for-byte unchanged.

### 17.2 Continuous integration

Every change runs formatting checks, linting, TypeScript checks, frontend tests, frontend
build, Rust tests, and Rust formatting/linting. Release candidates additionally compile
arm64 and x86_64 bundles and exercise the Universal packaging workflow.

### 17.3 Functional parity

Each migration domain has a compatibility checklist derived from Electron 1.9.6. A domain
is complete only when its automated tests pass and its user-visible workflows match that
checklist on both Apple Silicon and Intel hardware or equivalent CI runners.

## 18. Delivery Phases

### Phase 1: Engineering baseline

Repair the Vite entry, corrupted frontend files, TypeScript configuration, dependency set,
and Tauri versions. Main and floating windows build and open without Electron globals.

### Phase 2: Bridge, storage, and legacy migration

Implement the typed Tauri bridge, persistent configuration domains, atomic file operations,
and retryable read-only migration from existing Electron data.

### Phase 3: Mihomo functional loop

Implement configuration activation, lifecycle management, Controller REST and WebSocket
clients, profiles, proxy groups, rules, providers, connections, logs, and realtime traffic.

### Phase 4: System proxy and TUN

Complete system proxy state management, PAC, administrator-authorized TUN, sleep/wake
recovery, and verified toggle state.

### Phase 5: Profiles and overrides

Complete subscription scheduling, import workflows, YAML and JavaScript overrides, rules,
tunnels, validation, and error logs.

### Phase 6: Sub-Store and traffic persistence

Integrate the complete Sub-Store sidecar and restore historical traffic storage and views.

### Phase 7: Desktop integration

Restore tray behavior, floating window events, shortcuts, autostart, themes, deep links,
single-instance handling, and macOS lifecycle behavior.

### Phase 8: Backup, updater, and release readiness

Complete local, WebDAV, and Gist backup and restore; add signed Tauri updater artifacts;
produce arm64, x86_64, and Universal unsigned DMG releases through GitHub Actions.

Each phase must leave the repository buildable and produce a runnable application. A phase
cannot be accepted solely because backend code exists; its frontend workflow, recovery
behavior, and tests must also be complete.

## 19. Initial Success Criteria

Before feature migration begins, the engineering baseline is accepted only when:

- `pnpm typecheck` succeeds.
- `pnpm lint:check` succeeds.
- `pnpm build` succeeds and emits both window entry points.
- `cargo fmt --check` succeeds.
- `cargo clippy --all-targets --all-features -- -D warnings` succeeds.
- `cargo test` succeeds.
- A development build opens the main window without `window.electron` errors.
- The floating window can be created, shown, hidden, and closed through Tauri APIs.

These criteria form the boundary of the first implementation plan. Later phases receive
separate detailed plans so that independent subsystems are not combined into one oversized
execution plan.
