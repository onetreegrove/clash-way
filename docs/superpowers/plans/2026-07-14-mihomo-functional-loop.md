# Mihomo Functional Loop Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Restore a safe normal-user Mihomo loop that writes a validated runtime config, owns one child process, exposes health state, and serves the first Controller read operations to the existing renderer bridge.

**Architecture:** Rust owns the runtime config and child process. It resolves only the bundled architecture-specific Mihomo executable, starts it with an explicit config/data path, waits for Controller health, publishes state events, and stops only the child it started. Controller requests use loopback HTTP and emit existing namespaced groups/rules events. TUN and any permanent helper are out of scope.

**Tech Stack:** Rust 2021, Tokio, Reqwest, Tauri 2.11, serde_yaml, React/TypeScript bridge.

---

### Task 1: Runtime Config and Sidecar Lifecycle

**Files:** `src-tauri/src/core/mod.rs`, `src-tauri/src/lib.rs`, `src-tauri/Cargo.toml` as needed.

- [ ] Write failing Rust tests using a fake executable: controlled config becomes `data/runtime/config.yaml`; invalid executable/config fails before spawn; start waits for a fake Controller `/version`; duplicate starts reuse the owned child; stop terminates it; unexpected exit emits a bounded restart-state transition; no executable outside the resolved bundled path is launched.
- [ ] Replace the current shell sidecar/setuid implementation with `CoreState` holding a mutex-protected owned `tokio::process::Child`, lifecycle status, runtime paths, and bounded restart counter. Remove `install_setuid_helper` and `elevate_core_command`; no command may invoke `osascript`, copy to `/usr/local/bin`, or set setuid bits.
- [ ] Generate `data/runtime/config.yaml` from `ConfigState` controlled Mihomo config, force Controller to `127.0.0.1:<allocated-port>`, and write atomically. Validate through `mihomo -t -f <runtime>` before spawn. Preserve source config unchanged.
- [ ] Add commands `get_core_state`, `start_core`, `stop_core`, `restart_core`; emit `mihomo://state-changed` only after state transitions. Register state after migration recovery and config state setup; never auto-start in setup.
- [ ] Verify targeted and full Rust tests, format, check, and diff.

### Task 2: Controller Read Bridge

**Files:** `src-tauri/src/core/controller.rs`, `src-tauri/src/lib.rs`, `src/renderer/src/platform/mihomo.ts`, `src/renderer/src/utils/ipc.ts`, bridge tests.

- [ ] Add mocked-HTTP Rust tests for core-version, groups, and rules responses/errors when unhealthy.
- [ ] Implement loopback Controller client with a finite timeout and only read commands: `mihomo_version`, `mihomo_groups`, `mihomo_rules`. Events `mihomo://groups-changed` and `mihomo://rules-changed` follow a successful refresh/state restart.
- [ ] Add typed named-argument frontend wrappers, remove those functions from the positional proxy, and update only their direct hooks. Keep unimplemented mutations explicitly failing.
- [ ] Verify Rust/frontend tests, TypeScript, build, formatting, and diff.

### Task 3: Domain Verification

- [ ] Prove `rg -n 'setuid|/usr/local/bin|osascript' src-tauri/src/core` has no match.
- [ ] Run `pnpm test`, `pnpm typecheck`, `pnpm build`, `cargo test --manifest-path src-tauri/Cargo.toml`, `cargo fmt --manifest-path src-tauri/Cargo.toml --check`, `cargo check --manifest-path src-tauri/Cargo.toml --locked`, and `git diff --check`.

## Scope Boundaries

No TUN elevation, system proxy/PAC action, profile download/scheduler, override execution, WebSocket traffic, or Sub-Store startup occurs in this plan. Fake executables provide all process tests; local Mihomo binaries are never started by tests.
