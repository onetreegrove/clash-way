# Controller Mutations Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Restore the first safe Mihomo Controller mutations without exposing loopback credentials or allowing stale-core writes.

**Architecture:** The existing generation-bound `ActiveController` supplies loopback URL and secret to a Rust-only writer. Each command performs exactly one authenticated Controller mutation and re-checks the same Core generation before emitting a resource invalidation. Renderer calls use typed named argument wrappers; the legacy positional IPC proxy retains only still-unmigrated APIs.

**Tech Stack:** Rust, Reqwest, Tauri 2, React, TypeScript, Vitest.

---

### Task 1: Rust Controller Mutation Contract

- [ ] Add failing mock HTTP tests for: `PUT /proxies/{group}` with `{name}`; `DELETE /proxies/{group}`; `DELETE /connections/{id}`; `PATCH /rules/disable`; proxy/group delay GET query validation. Cover required Bearer auth, unsafe blank group/proxy/id rejection, 4xx/timeout, malformed delay JSON, and generation change after request preventing invalidation.
- [ ] Extend `ControllerClient` with private authenticated `put_json`, `patch_json`, `delete_json`, and query GET helpers. Paths use encoded path segments and operation-specific schema validation. No arbitrary URL or method command is exposed.
- [ ] Add commands `mihomo_change_proxy({ group, proxy })`, `mihomo_unfixed_proxy({ group })`, `mihomo_close_connection({ id })`, `mihomo_rules_disable({ rules })`, `mihomo_proxy_delay({ proxy, url?, timeout? })`, `mihomo_group_delay({ group, url?, timeout? })`. Validate nonempty identifiers, positive bounded timeout, and loopback-safe request parameters.
- [ ] Capture active controller generation before request; re-read it afterward. Emit `mihomo://groups-changed` only for successful proxy mutations, `mihomo://rules-changed` only for successful rule mutation, and no invalidation for connection/delay operations. If generation changed, return a retryable stale-core error rather than emitting.

### Task 2: Typed Renderer Bridge

- [ ] Add wrapper contract tests for all six commands and named envelopes.
- [ ] Extend `platform/mihomo.ts`; remove the six APIs from `IpcApi`/Proxy; re-export from `utils/ipc.ts`.
- [ ] Existing proxy, connection, and rule components retain function names but now reach typed wrappers. Do not migrate unrelated write APIs.
- [ ] Add failure-safe listener tests only where new event behavior changes cache refresh.

### Task 3: Verification

- [ ] Run Rust/controller mutation tests, full Rust tests, frontend tests, typecheck, production build, fmt/check, and diff check.
- [ ] Ensure no Controller command accepts a caller-supplied host, secret, arbitrary path, or raw HTTP method.
