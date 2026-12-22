# Controller Realtime Streams Implementation Plan

> **For agentic workers:** Implement each task with fake loopback WebSocket servers only. Do not start Mihomo, TUN, PAC, subscription download, or system proxy services.

**Goal:** Restore Mihomo Controller realtime traffic, memory, log, and connection streams without exposing the controller URL or secret to the renderer.

**Architecture:** A healthy core captures an internal `ActiveController` (loopback URL, optional bearer secret, generation) and starts one Rust supervisor per fixed Mihomo WebSocket endpoint. Each supervisor authenticates its WebSocket handshake, parses only its expected JSON shape, applies capped reconnect backoff, and checks the captured generation before every connection and frontend fan-out. Core lifecycle changes cancel supervisors and emit `null` to clear stale renderer state. The renderer has named typed listeners for the four event contracts and keeps existing pages/components as consumers.

**Tech Stack:** Rust, Tokio, tokio-tungstenite, Tauri 2 events, React, TypeScript, Vitest.

---

### Task 1: Generation-Bound Rust Stream Supervisors

- [ ] Add `tokio-tungstenite` and create fixed endpoint stream clients for `/traffic`, `/memory`, `/logs?level=info`, and `/connections`; never accept a renderer-supplied URL, path, or secret.
- [ ] Convert only an internal loopback `http://127.0.0.1:*` Controller endpoint to `ws://`; include the internal secret as Bearer authorization during the WebSocket handshake.
- [ ] Validate event frames before emission: traffic `{up,down}`, memory `{inuse,oslimit}`, logs `{type,payload}`, and connections totals/memory plus an optional array. Invalid text/binary frames are discarded safely.
- [ ] Reconnect with a bounded exponential delay, reset delay after a received valid frame, and stop immediately when the captured generation is no longer active or cancellation is signalled.
- [ ] Start supervisors only after a healthy core publishes its active controller generation. On stop, failure, unexpected exit, or restart, cancel them and emit `null` for each stream event. Credentials remain Rust-only.

### Task 2: Typed Renderer Stream Bridge

- [ ] Add typed `listenMihomoTraffic`, `listenMihomoMemory`, `listenMihomoLogs`, and `listenMihomoConnections` wrappers with `T | null` lifecycle payloads.
- [ ] Move traffic, memory, logs, connections, network topology, floating window, and traffic logger consumers off generic string IPC listeners.
- [ ] Clear transient stream state on `null` without changing user-visible layout or retained traffic-history semantics.

### Task 3: Tests and Verification

- [ ] Add fake loopback WebSocket tests covering authenticated handshakes, fixed paths/query, valid fan-out schema, malformed-frame rejection, bounded reconnect, generation-stale shutdown, and core stop cleanup.
- [ ] Add frontend wrapper/listener tests for exact event names, payload forwarding, delayed registration cleanup, and lifecycle null handling.
- [ ] Run focused and full Rust tests, frontend tests, typecheck, production build, formatting checks, and `git diff --check`.
