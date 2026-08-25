# macOS TUN Security Model

This document describes the security boundary of the macOS 13+ TUN migration.
It applies to both Apple Silicon and Intel builds.

## Current Boundary

The renderer can request only typed TUN operations:

- read the typed state snapshot;
- authorize the current session;
- enable or disable TUN;
- apply the existing typed TUN settings.

The renderer never supplies an executable path, shell command, PID, socket
path, runtime directory, lease token, or raw Mihomo configuration to the
privileged path. Rust resolves the packaged application and architecture-
specific Mihomo sidecar, canonicalizes fixed paths, validates file ownership
and permissions, and bounds every protocol frame and configuration payload.

Authorization starts a session-scoped supervisor through the absolute
`/usr/bin/osascript` administrator authorization flow. The supervisor is not
installed as a LaunchDaemon, LaunchAgent, SMJobBless helper, or other
persistent root component. It owns only an ephemeral session namespace and
terminates the privileged Mihomo process group when the lease, control
connection, application PID, or session ends.

## Unsigned and Ad-hoc Builds

Developer ID signing and Apple notarization are intentionally out of scope for
this phase. An unsigned or ad-hoc build therefore has a reduced local threat
model:

- the current executable and packaged sidecar are still canonicalized and
  checked for unsafe symlinks and group/world-writable permissions;
- the expected architecture-specific Mihomo hash is pinned in the build;
- the supervisor revalidates its executable and sidecar after elevation;
- these checks do not prove publisher identity or protect against a local
  attacker who can replace the entire unsigned application bundle.

The application must not silently present this reduced model as equivalent to
Apple trust. Release notes and support guidance should state that users may
need to approve an unsigned/adhoc application manually in macOS Privacy &
Security settings.

## Authorization Outcomes

Authorization cancellation and timeout are normal retryable outcomes. They do
not leave a supervisor or privileged Mihomo process running. A failed startup
commits the disabled/effective-direct state when required by the transaction,
while preserving a retryable error in the typed state snapshot. A later user
action can request authorization again without modifying the legacy Electron
directory.

Automated tests use fake authorization and process runners. They never invoke
real `osascript`, display an administrator prompt, create a TUN interface,
mutate DNS or system proxy settings, or launch the packaged Mihomo binary.

## Production Gate

Before distributing a generally trusted build, add all of the following:

1. Developer ID Application signing for the app, internal executable modes,
   and both architecture-specific Mihomo sidecars.
2. Hardened Runtime and reviewed entitlements for the exact privileged
   workflow.
3. Apple notarization and stapling for the `.app`/`.dmg` artifacts.
4. CI verification that signed identities, bundle hashes, sidecar hashes, and
   notarization tickets match the release metadata.

Until that gate is complete, the TUN feature should be treated as a local,
explicitly authorized capability rather than a publisher-authenticated system
extension.

