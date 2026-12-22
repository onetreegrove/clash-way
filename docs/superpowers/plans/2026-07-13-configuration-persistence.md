# Configuration Persistence Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Persist the Electron-compatible app, controlled Mihomo, profile-index, and override-index configuration in Tauri with atomic YAML writes and typed frontend command wrappers.

**Architecture:** A Rust `config` module owns an application-support directory and serializes `serde_json::Value` as YAML, retaining the Electron YAML schemas while avoiding a premature Rust mirror of every UI type. The store creates compatible defaults only when a file is absent, deep-merges only the two patchable configurations, atomically replaces writes, and emits a namespaced event after a successful command. The renderer uses explicit named-argument wrappers for these commands; it does not use the legacy positional-argument IPC proxy for migrated configuration calls.

**Tech Stack:** Tauri 2.11, Rust 2021, `serde_json`, `serde_yaml`, React 19, TypeScript 5.9, Vitest.

---

## Scope Boundaries

- Files remain YAML. The existing data schema is preserved; YAML formatting and key order are not a compatibility contract.
- The new root is Tauri's `app_data_dir()` with `config/app.yaml`, `config/mihomo.yaml`, `profiles/index.yaml`, and `overrides/index.yaml`.
- A missing file receives the Electron 1.9.6 default. A present file is read without silently rewriting it.
- This task does not start Mihomo, generate active configuration, import/download profile content, execute overrides, modify system proxy/TUN, or migrate old Electron data.
- Profile and override commands cover metadata index get/set only. Item CRUD and profile switching remain unavailable until the profiles and overrides domains own their corresponding content and lifecycle side effects.

## Target File Structure

| Path | Responsibility |
|---|---|
| `src-tauri/src/config/mod.rs` | Storage paths, YAML parsing/default initialization, deep merge, atomic write, Tauri commands, and unit tests. |
| `src-tauri/src/config/default-app.yaml` | Electron 1.9.6 `defaultConfig`, represented as serializable YAML. |
| `src-tauri/src/config/default-mihomo.yaml` | Electron 1.9.6 `defaultControledMihomoConfig`, with macOS `tun.device: utun1500`. |
| `src-tauri/src/config/default-profile-index.yaml` | Electron 1.9.6 default profile index (`items: []`). |
| `src-tauri/src/config/default-override-index.yaml` | Electron 1.9.6 default override index (`items: []`). |
| `src-tauri/src/lib.rs` | Construct and manage `ConfigState`, and register the eight configuration commands. |
| `src/renderer/src/platform/config.ts` | Typed named-argument wrappers for Tauri configuration commands. |
| `src/renderer/src/platform/config.test.ts` | Contract tests asserting command names and named argument objects. |
| `src/renderer/src/utils/ipc.ts` | Export migrated config wrappers and remove their entries from the positional-argument proxy. |
| `src/renderer/src/hooks/use-*.tsx` | Consume the typed wrappers while preserving current SWR/event behavior. |

### Task 1: Implement and Test the Rust Configuration Store

**Files:**
- Create: `src-tauri/src/config/mod.rs`
- Create: `src-tauri/src/config/default-app.yaml`
- Create: `src-tauri/src/config/default-mihomo.yaml`
- Create: `src-tauri/src/config/default-profile-index.yaml`
- Create: `src-tauri/src/config/default-override-index.yaml`
- Modify: `src-tauri/src/lib.rs`
- Test: `src-tauri/src/config/mod.rs`

- [ ] **Step 1: Write the failing store tests before production code**

Create `src-tauri/src/config/mod.rs` with test-only declarations that exercise a temporary root and expect these behaviours:

```rust
#[test]
fn missing_app_config_is_initialized_from_the_compatibility_default() {
    let temp = tempfile::tempdir().unwrap();
    let store = ConfigStore::new(temp.path().to_path_buf());

    let value = store.get(ConfigKind::App).unwrap();

    assert_eq!(value["core"], "mihomo");
    assert_eq!(value["sysProxy"]["enable"], false);
    assert!(temp.path().join("config/app.yaml").is_file());
}

#[test]
fn patch_deep_merges_app_values_but_replaces_nameserver_policy() {
    let temp = tempfile::tempdir().unwrap();
    let store = ConfigStore::new(temp.path().to_path_buf());
    store.write(ConfigKind::App, json!({"sysProxy": {"mode": "manual", "enable": false}, "nameserverPolicy": {"old": "1.1.1.1"}})).unwrap();

    let value = store.patch(ConfigKind::App, json!({"sysProxy": {"enable": true}, "nameserverPolicy": {"new": "8.8.8.8"}})).unwrap();

    assert_eq!(value["sysProxy"], json!({"mode": "manual", "enable": true}));
    assert_eq!(value["nameserverPolicy"], json!({"new": "8.8.8.8"}));
}

#[test]
fn patch_replaces_mihomo_dns_nameserver_policy_but_deep_merges_other_dns_fields() {
    let temp = tempfile::tempdir().unwrap();
    let store = ConfigStore::new(temp.path().to_path_buf());
    store.write(ConfigKind::Mihomo, json!({"dns": {"enable": true, "nameserver-policy": {"old": "1.1.1.1"}})).unwrap();

    let value = store.patch(ConfigKind::Mihomo, json!({"dns": {"ipv6": false, "nameserver-policy": {"new": "8.8.8.8"}}})).unwrap();

    assert_eq!(value["dns"]["enable"], true);
    assert_eq!(value["dns"]["ipv6"], false);
    assert_eq!(value["dns"]["nameserver-policy"], json!({"new": "8.8.8.8"}));
}

#[test]
fn failed_atomic_write_preserves_the_previous_file() {
    let temp = tempfile::tempdir().unwrap();
    let target = temp.path().join("config/app.yaml");
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    std::fs::write(&target, "core: mihomo\n").unwrap();

    assert!(atomic_write(&target, b"core: mihomo-alpha\n", |_, _| Err(io::Error::other("injected failure"))).is_err());

    assert_eq!(std::fs::read_to_string(target).unwrap(), "core: mihomo\n");
}
```

Add `tempfile = "3"` under `[dev-dependencies]` in `src-tauri/Cargo.toml`.

- [ ] **Step 2: Run the targeted tests and verify they fail because the store is absent**

Run:

```bash
cargo test --manifest-path src-tauri/Cargo.toml config::tests
```

Expected: compilation failure reporting missing `ConfigStore`, `ConfigKind`, and `atomic_write` declarations, rather than an unrelated build error.

- [ ] **Step 3: Add the exact Electron-compatible default YAML resources**

Copy all values from `/Users/justonetree/wwwroot/clash-party-tuari/clash-party/src/main/utils/template.ts` into the four resources. Keep YAML keys verbatim, including `mixed-port`, `find-process-mode`, `geo-auto-update`, `nameserver-policy`, and the nested `tun`, `dns`, `sniffer`, and `profile` objects. Use the macOS value `tun.device: utun1500`. The profile and override index resources are exactly:

```yaml
items: []
```

Do not introduce a `schemaVersion`: none of the four Electron schemas contains one, and this phase must not change their serialized shape.

- [ ] **Step 4: Implement the smallest store that satisfies the tests**

Implement `ConfigKind` with `App`, `Mihomo`, `ProfileIndex`, and `OverrideIndex`. Its paths must be:

```rust
fn relative_path(self) -> &'static str {
    match self {
        Self::App => "config/app.yaml",
        Self::Mihomo => "config/mihomo.yaml",
        Self::ProfileIndex => "profiles/index.yaml",
        Self::OverrideIndex => "overrides/index.yaml",
    }
}
```

Use `serde_yaml::from_str::<Value>` and `serde_yaml::to_string`. `get` creates a default only for `io::ErrorKind::NotFound`; parse errors and other I/O errors are returned without writing. `set` writes an entire JSON object. `patch` is valid only for App and Mihomo, rejects non-object patches, recursively merges object members, and replaces the two exception values exactly after the merge:

```rust
if kind == ConfigKind::App && patch_object.contains_key("nameserverPolicy") {
    merged["nameserverPolicy"] = patch_object["nameserverPolicy"].clone();
}

if kind == ConfigKind::Mihomo
    && patch_object.get("dns").and_then(Value::as_object).is_some_and(|dns| dns.contains_key("nameserver-policy"))
{
    merged["dns"]["nameserver-policy"] = patch_object["dns"]["nameserver-policy"].clone();
}
```

`atomic_write` must create the destination parent, create a uniquely named temporary file in that same directory with `create_new(true)`, write all bytes, call `sync_all`, then rename it to the destination. On every error before rename, delete the temporary file and leave the prior destination untouched. Use a `Mutex<()>` in `ConfigState` to serialize read-modify-write patches.

- [ ] **Step 5: Add commands and post-success events**

Expose these commands, all with Tauri named arguments:

```rust
get_app_config(state: State<'_, ConfigState>) -> Result<Value, String>
patch_app_config(app: AppHandle, state: State<'_, ConfigState>, patch: Value) -> Result<Value, String>
get_controled_mihomo_config(state: State<'_, ConfigState>) -> Result<Value, String>
patch_controled_mihomo_config(app: AppHandle, state: State<'_, ConfigState>, patch: Value) -> Result<Value, String>
get_profile_config(state: State<'_, ConfigState>) -> Result<Value, String>
set_profile_config(app: AppHandle, state: State<'_, ConfigState>, config: Value) -> Result<Value, String>
get_override_config(state: State<'_, ConfigState>) -> Result<Value, String>
set_override_config(app: AppHandle, state: State<'_, ConfigState>, config: Value) -> Result<Value, String>
```

After a successful write, emit the returned value with exactly one matching event: `config://app-changed`, `config://mihomo-changed`, `config://profiles-changed`, or `config://overrides-changed`. Import `tauri::Emitter`; do not emit before storage succeeds. In `lib.rs`, calculate `app.path().app_data_dir()?`, manage `ConfigState::new(root)`, and register all eight commands. Do not initialize configuration files during application startup; first read owns initialization.

- [ ] **Step 6: Run the Rust regression suite and formatting**

Run:

```bash
cargo test --manifest-path src-tauri/Cargo.toml config::tests
cargo fmt --manifest-path src-tauri/Cargo.toml --check
cargo check --manifest-path src-tauri/Cargo.toml --locked
```

Expected: every config store test passes, formatting has no diff, and the registered commands compile.

- [ ] **Step 7: Commit checkpoint**

The repository policy sets `auto_commit: false`. Do not stage or commit. Record: `Skipping git operation (auto_commit: false).`

### Task 2: Add Typed Renderer Configuration Wrappers

**Files:**
- Create: `src/renderer/src/platform/config.ts`
- Create: `src/renderer/src/platform/config.test.ts`
- Modify: `src/renderer/src/utils/ipc.ts`
- Modify: `src/renderer/src/hooks/use-app-config.tsx`
- Modify: `src/renderer/src/hooks/use-controled-mihomo-config.tsx`
- Modify: `src/renderer/src/hooks/use-profile-config.tsx`
- Modify: `src/renderer/src/hooks/use-override-config.tsx`

- [ ] **Step 1: Write failing contract tests before wrappers**

Mock `@tauri-apps/api/core` as the existing `tauri.test.ts` does, then assert every wrapper makes exactly one named invocation. At minimum include:

```ts
it('patches application configuration through the named patch argument', async () => {
  await patchAppConfig({ appTheme: 'dark' });

  expect(invoke).toHaveBeenCalledWith('patch_app_config', {
    patch: { appTheme: 'dark' }
  });
});

it('replaces profile metadata through the named config argument', async () => {
  const config: IProfileConfig = { current: 'alpha', items: [] };

  await setProfileConfig(config);

  expect(invoke).toHaveBeenCalledWith('set_profile_config', { config });
});

it('does not pass obsolete force arguments to configuration reads', async () => {
  await getOverrideConfig();

  expect(invoke).toHaveBeenCalledWith('get_override_config', undefined);
});
```

- [ ] **Step 2: Run the focused frontend test and verify it fails for the missing module**

Run:

```bash
pnpm test -- src/renderer/src/platform/config.test.ts
```

Expected: the test fails because `./config` has not yet been implemented.

- [ ] **Step 3: Implement explicit wrappers only for migrated configuration metadata**

Create `platform/config.ts` with these function contracts and no generic command name parameter:

```ts
export const getAppConfig = (): Promise<IAppConfig> => invokeCommand('get_app_config');
export const patchAppConfig = (patch: Partial<IAppConfig>): Promise<IAppConfig> =>
  invokeCommand('patch_app_config', { patch });
export const getControledMihomoConfig = (): Promise<Partial<IMihomoConfig>> =>
  invokeCommand('get_controled_mihomo_config');
export const patchControledMihomoConfig = (patch: Partial<IMihomoConfig>): Promise<Partial<IMihomoConfig> =>
  invokeCommand('patch_controled_mihomo_config', { patch });
export const getProfileConfig = (): Promise<IProfileConfig> => invokeCommand('get_profile_config');
export const setProfileConfig = (config: IProfileConfig): Promise<IProfileConfig> =>
  invokeCommand('set_profile_config', { config });
export const getOverrideConfig = (): Promise<IOverrideConfig> => invokeCommand('get_override_config');
export const setOverrideConfig = (config: IOverrideConfig): Promise<IOverrideConfig> =>
  invokeCommand('set_override_config', { config });
```

`force` is intentionally removed because the Rust store has no stale in-memory cache. Do not add wrappers for profile item CRUD, profile selection, override item CRUD, or override content in this task.

- [ ] **Step 4: Route the four configuration reads/writes through the wrappers**

In `utils/ipc.ts`, import and explicitly re-export the eight functions. Remove those eight names from `IpcApi` and from the `Proxy` destructuring so all migrated config calls bypass positional argument translation. Keep unrelated legacy functions unchanged and still fail explicitly when called with positional arguments.

Update the four configuration hooks to import the appropriate wrappers from `@renderer/platform/config`. They retain their current SWR keys, error UI, `config://*` listener names, cancellation-safe cleanup, and public hook interfaces. `use-profile-config.tsx` and `use-override-config.tsx` retain their item action functions for compilation, but those actions remain routed to the existing unimplemented facade until their domain tasks; do not make them report a fabricated successful result.

- [ ] **Step 5: Run focused frontend tests and static verification**

Run:

```bash
pnpm test -- src/renderer/src/platform/config.test.ts src/renderer/src/platform/tauri.test.ts
pnpm typecheck
rg -n "getAppConfig:|patchAppConfig:|getControledMihomoConfig:|patchControledMihomoConfig:|getProfileConfig:|setProfileConfig:|getOverrideConfig:|setOverrideConfig:" src/renderer/src/utils/ipc.ts
```

Expected: tests and typecheck pass. The final `rg` reports no migrated configuration names in `IpcApi`, proving the proxy does not own them.

- [ ] **Step 6: Commit checkpoint**

The repository policy sets `auto_commit: false`. Do not stage or commit. Record: `Skipping git operation (auto_commit: false).`

### Task 3: Verify the Configuration Domain Boundary

**Files:**
- Modify: `docs/superpowers/plans/2026-07-13-configuration-persistence.md` checkboxes only
- Test: repository-level checks

- [ ] **Step 1: Check that no configuration command starts a sidecar or system operation**

Run:

```bash
rg -n "Command::new|spawn\(|start_core|start_pac|set_system_proxy|elevate" src-tauri/src/config src/renderer/src/platform/config.ts
```

Expected: no matches. Investigate any match before accepting this domain.

- [ ] **Step 2: Run the complete applicable verification suite**

Run:

```bash
pnpm lint:check
pnpm typecheck
pnpm test
pnpm build
cargo fmt --manifest-path src-tauri/Cargo.toml --check
cargo test --manifest-path src-tauri/Cargo.toml
cargo check --manifest-path src-tauri/Cargo.toml --locked
git diff --check
```

Expected: all commands exit 0. Do not claim the configuration domain complete until this fresh evidence exists.

- [ ] **Step 3: Record known follow-up boundaries**

Record that the next independent task is read-only, retryable legacy data migration. It must copy legacy YAML and asset files into a temporary destination and activate only after validation; it may not alter the old directory. The later profiles-and-overrides domain must add profile/override content CRUD, side effects, validation, subscriptions, and lifecycle commands before the full provider tree is mounted.

## Plan Self-Review

- Scope coverage: storage layout, Electron-compatible YAML defaults, atomic writes, merge exceptions, command/event contract, and frontend wrappers each map to a concrete task.
- Placeholder scan: no deferred implementation steps are used for in-scope persistence work; later lifecycle functions are explicitly excluded.
- Type consistency: Rust command parameter names are `patch` and `config`, exactly matching TypeScript wrappers; event names match the approved migration design.
