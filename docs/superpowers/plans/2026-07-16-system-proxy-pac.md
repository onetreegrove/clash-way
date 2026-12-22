# macOS System Proxy and PAC Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Restore Electron-compatible macOS system proxy and PAC behavior without allowing renderer state to claim success before the operating system change succeeds.

**Architecture:** A Rust-owned `SystemProxyState` serializes every transition and is the only owner of session-applied proxy state. It enumerates active macOS network services through an injectable command runner, applies manual HTTP/HTTPS/SOCKS or PAC settings, verifies command success, and rolls back partial transitions on failure. A separately managed loopback PAC server serves the configured script from a dynamic port and has an explicit shutdown handle. Backend commands update `app.yaml` only after the OS transition succeeds and emit the existing app-config event; renderer consumers call typed named-argument wrappers.

**Tech Stack:** Rust, Tokio, Axum, Tauri 2, macOS `networksetup`, React, TypeScript, Vitest.

---

### Task 1: Rust macOS Proxy Engine

- [x] Add fake-runner tests for network service parsing, manual HTTP/HTTPS/SOCKS enablement, bypass propagation, PAC enablement, selective disable, partial-failure rollback, and serialized transitions. Tests must never invoke the host `networksetup`.
- [x] Replace the single-default-service `sysproxy` path with a macOS-only command-runner abstraction. Enumerate all enabled network services and treat every non-zero command exit as an error with service/action context.
- [x] Add `SystemProxyState` with a transition lock and session-owned applied settings. Disable only settings still matching values installed by this app; do not restore or overwrite unrelated external proxy configuration.
- [x] Resolve manual proxy host from `sysProxy.host` (blank/missing defaults to `127.0.0.1`), port from controlled Mihomo `mixed-port`, and bypass from `sysProxy.bypass`. Reject invalid host, missing/zero port, invalid mode, and malformed PAC input.

### Task 2: Managed PAC Server

- [x] Add loopback HTTP tests for configured script delivery, `%mixed-port%` substitution, dynamic port publication, PAC MIME type, no-cache headers, and stop/restart behavior.
- [x] Refactor PAC hosting into an explicit manager with a current script, bound port, and shutdown handle. Bind only `127.0.0.1:0` and expose only `GET /pac`.
- [x] Start PAC before enabling auto proxy; stop it after PAC is disabled or when switching to manual. If OS application fails, stop the newly started PAC server and retain the previous committed mode.

### Task 3: Transactional Commands and Config Synchronization

- [x] Add commands for applying full proxy settings, toggling the stored settings, reading runtime proxy status, and reading the PAC port. Commands accept typed values only and never accept an executable, arbitrary command, or arbitrary PAC URL.
- [x] Apply OS changes first, persist `sysProxy` only after success, and emit `config://app-changed` from the committed backend value. On config-write failure, roll the OS transition back where possible and return a structured error that makes the actual state explicit.
- [x] Restore `sysProxy.enable` during application startup using the same serialized backend path. On startup failure, persist/emit `enable: false`; do not guess or restore external settings not installed in this process.

### Task 4: Typed Renderer Migration

- [x] Add typed wrapper tests for full apply, enable toggle, state read, PAC port read, and exact snake_case command envelopes.
- [x] Migrate `triggerSysProxy` and `getPacPort` consumers from the legacy dynamic IPC proxy to the typed platform module.
- [x] Update the sidebar switcher and settings save flow so the renderer does not patch `sysProxy.enable` before OS success. Keep existing UI, configuration keys, and user interaction flow.
- [x] Await proxy refresh after mixed-port changes and surface failures through the existing error/toast behavior.

### Task 5: Verification

- [x] Run focused Rust proxy/PAC tests and frontend wrapper/component tests.
- [ ] Run full Rust tests single-threaded, frontend tests, typecheck, production build, `cargo fmt --check`, `cargo check --locked`, and `git diff --check`.
- [ ] Confirm tests never start Mihomo, TUN, or execute a real system-proxy mutation.
