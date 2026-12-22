# Profiles and Runtime Config Implementation Plan

**Goal:** Restore local profile storage and safe profile activation while retaining the existing `profiles/index.yaml` metadata format and renderer workflow.

**Architecture:** A Rust `ProfileState` owns profile YAML files below the app data directory and serializes profile mutations. It composes selected profile YAML with the controlled Mihomo configuration and a small YAML-only base override, then lets `CoreState` validate and atomically activate the candidate. `CoreState` retains controller ownership: profile content cannot replace its generated controller endpoint or expose its secret. When the core is running, a selected-profile change first attempts Controller hot reload when enabled; any failed validation/reload leaves the profile index and active runtime untouched. Restart remains an explicit controlled path when hot reload is disabled.

**Scope:** Local profile content, index metadata, candidate generation and validation, activation/switching, typed commands, and focused renderer hooks. Subscription downloads, scheduling, JS overrides, full YAML override management, WebSocket streams, TUN, and PAC are excluded.

## Task 1: Profile Files and Candidate Generation

- [ ] Add tests for id/path validation, local profile read/write, metadata mutations, and preserved `profiles/index.yaml` layout.
- [ ] Add a profile state/service that only resolves a generated file name within `profiles/`, refuses traversal/symlinks, and writes profile YAML atomically.
- [ ] Compose selected profile YAML with controlled Mihomo configuration and base YAML override using the existing deep-merge semantics; reject invalid/non-object YAML.
- [ ] Remove runtime-controlled keys from profile input and force controller/data-owned fields after merging.

## Task 2: Safe Activation and Switching

- [ ] Extend `CoreState` with candidate validation and atomic runtime activation APIs that can be tested with a fake Mihomo executable.
- [ ] Verify candidates before replacing `data/runtime/config.yaml`; preserve the prior runtime on failures.
- [ ] Switch an inactive core by committing candidate/runtime/index atomically in logical order.
- [ ] For a running core, honour `app.useHotReloadProfile`: hot reload is attempted before metadata/runtime commit; failures leave prior selection/runtime valid. With hot reload disabled, report a controlled restart-required outcome without silently stopping the core.
- [ ] Optionally close connections only after a successful hot reload when configured; controller credentials remain Rust-only.

## Task 3: Renderer Bridge and Verification

- [ ] Add explicit Tauri commands and events for profile content, metadata operations, and profile selection; remove only these migrated operations from the positional IPC proxy.
- [ ] Add typed frontend wrappers and update the existing profile hook without changing page/UI interactions.
- [ ] Run Rust tests, frontend tests/typecheck/build, Cargo format/check, and diff check. Tests use only fake sidecars and loopback mock HTTP.
