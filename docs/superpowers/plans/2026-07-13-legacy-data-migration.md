# Legacy Data Migration Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Copy macOS Clash Party/Mihomo Party data into Clash Way once without altering the old directory, and leave any failure retryable.

**Architecture:** A Rust `migration` module detects only `~/Library/Application Support/Clash Party` and `~/Library/Application Support/Mihomo Party`. It copies an explicit allow-list to a staging directory below Clash Way app data, validates YAML before activation, never overwrites existing Clash Way files, and persists state at `data/migration/state.json`.

**Tech Stack:** Rust 2021, Tauri 2.11, serde_json, serde_yaml, tempfile.

---

### Task 1: Read-only Migration Engine

**Files:**
- Create: `src-tauri/src/migration/mod.rs`
- Modify: `src-tauri/src/lib.rs`
- Test: `src-tauri/src/migration/mod.rs`

- [ ] **Step 1: Write failing tests**

Use temporary `home`, `legacy`, and `target` roots. Test that discovery returns only existing known roots; successful migration maps `config.yaml` to `config/app.yaml` and leaves a byte-for-byte source snapshot unchanged; invalid `config.yaml` fails without target activation and records retryable `failed`; an existing target `config/app.yaml` is skipped rather than overwritten; symlinks are rejected. Run `cargo test --manifest-path src-tauri/Cargo.toml migration::tests` and observe the missing-module failure.

- [ ] **Step 2: Implement data model and safe staging**

Define serializable `MigrationStatus` with `not_started`, `running`, `completed`, `failed`; `MigrationError { code, message, retryable }`; and `MigrationReport { status, source, started_at, completed_at, copied, skipped, errors }`. Use `MigrationStore { root, lock }`; persist reports atomically to `data/migration/state.json`; interpret stale `running` state as retryable failed.

Allow only `config.yaml`, `mihomo.yaml`, `profile.yaml`, `override.yaml`, and regular files below `profiles`, `override`, `themes`, `rules`, `substore`. Map them respectively to `config/app.yaml`, `config/mihomo.yaml`, `profiles/index.yaml`, `overrides/index.yaml`, `profiles`, `overrides`, `themes`, `rules`, `substore`. Reject symlinks and non-regular entries with `symlink_metadata`; never invoke a write, rename, remove, permission change, or directory creation on a source path. Exclude runtime work, test, logs, tasks, temp, PID, and cache files.

- [ ] **Step 3: Validate and activate**

Validate staged app/mihomo/profile-index/override-index YAML and all copied profile YAML before activation. Keep JS, theme, rule, and Sub-Store payload opaque after path safety validation. Activate only non-existing targets; record existing target paths as skipped. On any activation failure preserve old targets, move staging into `data/migration/failed`, and write failed state. On success remove staging and write completed report.

- [ ] **Step 4: Add commands**

Manage `MigrationState` from the Tauri app-data root and register `get_legacy_migration_state`, `discover_legacy_data`, and `run_legacy_migration({ source })`. Reject non-discovered sources, serialize attempts, and emit `migration://state-changed` only after state persistence. Do not run migration in `.setup()` and do not start sidecars/system services.

- [ ] **Step 5: Verify**

Run `cargo test --manifest-path src-tauri/Cargo.toml migration::tests`, `cargo fmt --manifest-path src-tauri/Cargo.toml --check`, `cargo check --manifest-path src-tauri/Cargo.toml --locked`, and `git diff --check`. Do not stage or commit because `auto_commit: false`.

### Task 2: Domain Verification

- [ ] Review every mutating filesystem call in `src-tauri/src/migration/mod.rs` to prove it targets only app data/staging, never legacy source.
- [ ] Run `pnpm test`, `pnpm typecheck`, `pnpm build`, `cargo test --manifest-path src-tauri/Cargo.toml`, `cargo fmt --manifest-path src-tauri/Cargo.toml --check`, `cargo check --manifest-path src-tauri/Cargo.toml --locked`, and `git diff --check`.

## Plan Self-Review

The plan tests source immutability, staging validation, no overwrite, retryable state, and known-root restriction. It intentionally excludes profile lifecycle, backup, traffic history, and service startup.
