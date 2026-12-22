use super::{
    assets::{
        activate_root_config, discard_root_candidate, elevated_controller, stage_root_config,
    },
    authorization::{proof_matches_hash, MacPeerCredentialVerifier, PeerCredentialVerifier},
    lifecycle::{
        configure_socket_permissions, create_session_tree, PendingLease, SupervisorArgs,
        ROOT_RUN_BASE,
    },
    paths::{CodeSignatureStatus, CodeSignatureVerifier, MacCodeSignatureVerifier},
    private_controller,
    protocol::{self, ConnectionRole, ErrorCode, HelloPhase, Message, PROTOCOL_VERSION},
    relay::{BoundRelay, RelayHandle},
};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    fs::{self, OpenOptions},
    future::Future,
    io::{Read, Write},
    os::fd::AsRawFd,
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        process::ExitStatusExt,
    },
    path::{Path, PathBuf},
    pin::Pin,
    process::Stdio,
    sync::{Arc, Mutex as StdMutex},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    process::{Child, Command},
    time::{interval, timeout},
};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
#[cfg(not(test))]
const CORE_TERM_TIMEOUT: Duration = Duration::from_secs(3);
#[cfg(test)]
const CORE_TERM_TIMEOUT: Duration = Duration::from_millis(300);
#[cfg(not(test))]
const CORE_KILL_TIMEOUT: Duration = Duration::from_secs(2);
#[cfg(test)]
const CORE_KILL_TIMEOUT: Duration = Duration::from_millis(300);
const VALIDATION_TIMEOUT: Duration = Duration::from_secs(5);
const DNS_OPERATION_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_STDERR_BYTES: usize = 16 * 1024;
const PRIVATE_HEALTH_TIMEOUT: Duration = Duration::from_secs(10);
const PRIVATE_HEALTH_RETRY_INTERVAL: Duration = Duration::from_millis(100);
const CAPABILITY_RELEASE_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_MIHOMO_SIDECAR_BYTES: u64 = 128 * 1024 * 1024;
const CANDIDATE_CLEANUP_UNCERTAIN: &str = "TUN candidate cleanup is uncertain";
const VALIDATOR_CLEANUP_UNCERTAIN: &str = "TUN validator cleanup is uncertain";
const VALIDATION_REJECTED: &str = "TUN validator rejected candidate";
const RELOAD_COMMIT_UNCERTAIN: &str = "TUN reload commit is uncertain";
const RELAY_LIFECYCLE_MESSAGE: &str = "privileged controller relay failed";
#[cfg(target_arch = "aarch64")]
const EXPECTED_MIHOMO_SHA256: &str =
    "909d7c1be413e9f3e87990a23e7392ee48ce947ae158b23d399b97d191ac1907";
#[cfg(target_arch = "x86_64")]
const EXPECTED_MIHOMO_SHA256: &str =
    "98c752f8e5de8e50134ea2e377ea9d918980668b52628427f71fbd5c202a1eca";

pub(crate) async fn run(args: SupervisorArgs) -> Result<(), String> {
    if unsafe { libc::geteuid() } != 0 {
        return Err("TUN supervisor requires effective uid 0".into());
    }
    validate_fixed_binaries(&args)?;
    ensure_root_base()?;
    let namespace = create_session_tree(&args)?;
    let result = async {
        let mut session_args = args.clone();
        session_args.mihomo_executable = copy_verified_sidecar(&args)?;
        run_in_namespace(&session_args).await
    }
    .await;
    // Only the atomically-created namespace is ever removed. A preexisting path
    finish_namespace_cleanup(
        result,
        fs::remove_dir_all(&namespace).map_err(|error| error.to_string()),
    )
}

pub(crate) fn finish_namespace_cleanup(
    result: Result<(), String>,
    cleanup: Result<(), String>,
) -> Result<(), String> {
    match (result, cleanup) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(error), Ok(())) => Err(error),
        (Ok(()), Err(cleanup)) => Err(format!(
            "TUN supervisor exited but namespace cleanup failed: {cleanup}"
        )),
        (Err(error), Err(cleanup)) => Err(format!(
            "{error}; additionally namespace cleanup failed: {cleanup}"
        )),
    }
}

async fn run_in_namespace(args: &SupervisorArgs) -> Result<(), String> {
    let listener = UnixListener::bind(&args.socket_path)
        .map_err(|error| format!("failed to bind fixed TUN socket: {error}"))?;
    configure_socket_permissions(&args.socket_path, args.app_uid)?;
    let (stream, _) = timeout(HANDSHAKE_TIMEOUT, listener.accept())
        .await
        .map_err(|_| "TUN control handshake timed out".to_string())?
        .map_err(|error| format!("failed to accept TUN control: {error}"))?;
    let verifier = MacPeerCredentialVerifier;
    let peer = verifier.verify(&stream)?;
    if peer.uid != args.app_uid || peer.pid != args.app_pid {
        return Err("TUN control peer identity does not match the expected app".into());
    }
    let mut control = BufReader::new(stream);
    let hello = timeout(HANDSHAKE_TIMEOUT, protocol::read_handshake(&mut control))
        .await
        .map_err(|_| "TUN control proof timed out".to_string())??;
    let control_request_id = match hello {
        Message::Hello {
            request_id,
            phase: HelloPhase::Authenticate,
            role: ConnectionRole::Control,
            nonce: Some(nonce),
            lease_token: None,
            client_pid,
            app_uid,
            supervisor_pid: None,
            ..
        } if client_pid == args.app_pid
            && app_uid == args.app_uid
            && proof_matches_hash(&nonce, &args.nonce_hash) =>
        {
            request_id
        }
        _ => return Err("TUN control authentication failed".into()),
    };
    write_message(
        control.get_mut(),
        &Message::Hello {
            version: PROTOCOL_VERSION,
            request_id: control_request_id,
            phase: HelloPhase::Ready,
            role: ConnectionRole::Control,
            nonce: None,
            lease_token: None,
            client_pid: args.app_pid,
            app_uid: args.app_uid,
            supervisor_pid: Some(std::process::id()),
        },
    )
    .await?;

    let mut pending: Option<PendingLease> = None;
    let mut app_watch = interval(Duration::from_millis(250));
    loop {
        if pending.as_ref().is_some_and(PendingLease::is_expired) {
            pending = None;
        }
        tokio::select! {
            request = protocol::read(&mut control) => {
                match request {
                    Ok(Message::PrepareLease { request_id, lease_pid, .. }) if pending.is_none() => {
                        let token = random_token()?;
                        pending = Some(PendingLease::new(lease_pid, &token)?);
                        write_message(control.get_mut(), &Message::LeasePrepared {
                            version: PROTOCOL_VERSION, request_id, lease_token: token,
                        }).await?;
                    }
                    Ok(Message::PrepareLease { request_id, .. }) => {
                        write_error(control.get_mut(), request_id, ErrorCode::Busy, "a TUN lease is already pending").await?;
                    }
                    Ok(Message::SetDns { request_id, service, servers, .. }) => {
                        handle_set_dns(control.get_mut(), request_id, service, servers).await?;
                    }
                    Ok(Message::Shutdown { .. }) => return Ok(()),
                    Ok(Message::Stop { .. }) if pending.is_some() => {
                        pending = None;
                    }
                    Ok(message) => {
                        write_error(control.get_mut(), request_id(&message), ErrorCode::InvalidRequest, "operation is not valid without an active lease").await?;
                    }
                    Err(_) => return Ok(()),
                }
            }
            accepted = listener.accept() => {
                let (lease, _) = accepted.map_err(|error| format!("failed to accept TUN lease: {error}"))?;
                let peer = match verifier.verify(&lease) {
                    Ok(peer) => peer,
                    Err(_) => { drop(lease); continue; }
                };
                if !pending.as_ref().is_some_and(|grant| grant.matches_peer(peer, args.app_uid)) {
                    drop(lease);
                    continue;
                }
                if pending.is_none() {
                    drop(lease);
                    continue;
                }
                let outcome = run_active_lease(args, &mut control, lease, &mut pending, &verifier).await?;
                if outcome == ActiveOutcome::Shutdown { return Ok(()) }
            }
            _ = app_watch.tick() => {
                if !process_exists(args.app_pid) { return Ok(()) }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ActiveOutcome {
    Continue,
    Shutdown,
}

enum ReadinessFailure {
    Cancelled(ActiveOutcome),
    Failed(String),
}

async fn run_active_lease(
    args: &SupervisorArgs,
    control: &mut BufReader<UnixStream>,
    lease: UnixStream,
    pending: &mut Option<PendingLease>,
    verifier: &dyn PeerCredentialVerifier,
) -> Result<ActiveOutcome, String> {
    let peer = verifier.verify(&lease)?;
    let mut lease = BufReader::new(lease);
    let hello = timeout(HANDSHAKE_TIMEOUT, protocol::read_handshake(&mut lease))
        .await
        .map_err(|_| "TUN lease handshake timed out".to_string())??;
    let (hello_id, claimed_pid, claimed_uid, token) = match hello {
        Message::Hello {
            request_id,
            phase: HelloPhase::Authenticate,
            role: ConnectionRole::Lease,
            nonce: None,
            lease_token: Some(token),
            client_pid,
            app_uid,
            supervisor_pid: None,
            ..
        } => (request_id, client_pid, app_uid, token),
        _ => return Err("invalid TUN lease hello".into()),
    };
    if !PendingLease::consume(
        pending,
        peer,
        args.app_uid,
        claimed_pid,
        claimed_uid,
        &token,
    ) {
        write_error(
            lease.get_mut(),
            hello_id,
            ErrorCode::Unauthorized,
            "TUN lease authentication failed",
        )
        .await?;
        return Ok(ActiveOutcome::Continue);
    }
    write_message(
        lease.get_mut(),
        &Message::Hello {
            version: PROTOCOL_VERSION,
            request_id: hello_id,
            phase: HelloPhase::Ready,
            role: ConnectionRole::Lease,
            nonce: None,
            lease_token: None,
            client_pid: claimed_pid,
            app_uid: args.app_uid,
            supervisor_pid: Some(std::process::id()),
        },
    )
    .await?;
    let start = timeout(HANDSHAKE_TIMEOUT, protocol::read(&mut lease))
        .await
        .map_err(|_| "TUN lease start timed out".to_string())??;
    let (start_id, config) = match start {
        Message::Start {
            request_id, config, ..
        } => (request_id, config),
        message => {
            write_error(
                lease.get_mut(),
                request_id(&message),
                ErrorCode::InvalidRequest,
                "lease expected one fixed start request",
            )
            .await?;
            return Ok(ActiveOutcome::Continue);
        }
    };
    if let Some(outcome) = pre_active_outcome(args, control, &lease)? {
        return Ok(outcome);
    }
    let private_socket = match private_controller_socket(args) {
        Ok(socket) => socket,
        Err(_) => {
            return send_start_error(
                &mut lease,
                start_id,
                ErrorCode::Internal,
                "privileged controller path is unavailable",
            )
            .await;
        }
    };
    match fs::remove_file(&private_socket) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => {
            return send_start_error(
                &mut lease,
                start_id,
                ErrorCode::Internal,
                "privileged controller path cannot be prepared",
            )
            .await
        }
    }
    let (private_config, controller) = match private_runtime_config(&config, &private_socket) {
        Ok(config) => config,
        Err(_) => {
            return send_start_error(
                &mut lease,
                start_id,
                ErrorCode::ValidationFailed,
                "TUN runtime configuration failed privileged validation",
            )
            .await
        }
    };
    let bound_relay = match BoundRelay::bind(&controller.address, private_socket.clone()).await {
        Ok(relay) => relay,
        Err(_) => {
            return send_start_error(
                &mut lease,
                start_id,
                ErrorCode::EndpointUnavailable,
                "privileged controller endpoint is unavailable",
            )
            .await
        }
    };
    if let Some(outcome) = pre_active_outcome(args, control, &lease)? {
        return Ok(outcome);
    }
    let staged = match stage_root_config(args, &private_config, 1) {
        Ok(staged) => staged,
        Err(error) => {
            if cleanup_is_uncertain(&error) {
                return Err(error);
            }
            return send_start_error(
                &mut lease,
                start_id,
                ErrorCode::ValidationFailed,
                "TUN runtime assets failed privileged validation",
            )
            .await;
        }
    };
    if let Some(outcome) = pre_active_outcome(args, control, &lease)? {
        discard_root_candidate(&staged)?;
        return Ok(outcome);
    }
    let validation = validate_root_config(args, &staged.path).await;
    let rejection = match validation {
        Ok(()) => None,
        Err(error @ RootValidationFailure::Rejected(_)) => Some(error),
        Err(error @ RootValidationFailure::CleanupUncertain(_)) => {
            return Err(
                finish_validation_failure(error, discard_root_candidate(&staged))
                    .expect_err("validator cleanup uncertainty is always fatal"),
            );
        }
    };
    if let Some(outcome) = pre_active_outcome(args, control, &lease)? {
        discard_root_candidate(&staged)?;
        return Ok(outcome);
    }
    if let Some(error) = rejection {
        match finish_validation_failure(error, discard_root_candidate(&staged)) {
            Ok(_) => {
                return send_start_error(
                    &mut lease,
                    start_id,
                    ErrorCode::ValidationFailed,
                    "Mihomo rejected the privileged runtime configuration",
                )
                .await;
            }
            Err(fatal) => return Err(fatal),
        }
    }
    if let Some(outcome) = pre_active_outcome(args, control, &lease)? {
        discard_root_candidate(&staged)?;
        return Ok(outcome);
    }
    let mut child = match spawn_root_core(args, &staged.path) {
        Ok(child) => child,
        Err(error) => {
            discard_root_candidate(&staged)?;
            let (code, message) = classify_spawn_failure(&error);
            return send_start_error(&mut lease, start_id, code, message).await;
        }
    };
    let pgid = require_child_pgid(&mut child, "root Mihomo").await?;
    let stderr = Arc::new(StdMutex::new(VecDeque::with_capacity(MAX_STDERR_BYTES)));
    let stderr_task = child.stderr.take().map(|mut stream| {
        let stderr = Arc::clone(&stderr);
        tokio::spawn(async move { capture_stderr(&mut stream, stderr).await })
    });
    let readiness = wait_for_private_health(
        &private_socket,
        &controller.secret,
        &mut child,
        args,
        control,
        &lease,
    )
    .await;
    let mut relay = None;
    let mut pre_active_cancelled = None;
    let active_result = match readiness {
        Ok(()) => match activate_root_config(args, &staged) {
            Ok(_) => {
                let mut active_relay = bound_relay.start();
                let result = drive_active_lease(
                    args,
                    control,
                    &mut lease,
                    &mut child,
                    pgid,
                    start_id,
                    staged.revision,
                    &controller,
                    staged.root.clone(),
                    &private_socket,
                    &mut active_relay,
                )
                .await;
                relay = Some(active_relay);
                result
            }
            Err(error) => Err(error),
        },
        Err(ReadinessFailure::Cancelled(outcome)) => {
            pre_active_cancelled = Some(outcome);
            Err("privileged start was cancelled before readiness".into())
        }
        Err(ReadinessFailure::Failed(error)) => Err(error),
    };
    let status = reap_group_before_release(&mut child, pgid).await;
    if let Some(task) = stderr_task {
        let _ = task.await;
    }
    let stderr_snapshot = stderr
        .lock()
        .map(|ring| ring.iter().copied().collect::<Vec<_>>())
        .unwrap_or_default();
    if let Some(outcome) = pre_active_cancelled {
        let _ = remove_private_controller_socket(&private_socket);
        discard_root_candidate(&staged)?;
        return Ok(outcome);
    }
    let (outcome, cause, core_exited) = match active_result {
        Ok(active) => active,
        Err(error) => {
            if relay.is_some() {
                let notification = active_failure_notification(start_id, &error, &status);
                let release = release_active_capability(
                    relay.take(),
                    &mut lease,
                    &notification,
                    &private_socket,
                )
                .await;
                let revisions = cleanup_lease_revision_state(args);
                let mut failures = vec![error];
                if let Err(error) = release {
                    failures.push(error);
                }
                if let Err(error) = revisions {
                    failures.push(error);
                }
                return Err(failures.join("; "));
            }
            let (code, message) = classify_readiness_failure(&error, &stderr_snapshot);
            let response = send_start_error(&mut lease, start_id, code, message).await;
            if let Err(cleanup) = discard_root_candidate(&staged) {
                return Err(format!("{error}; {CANDIDATE_CLEANUP_UNCERTAIN}: {cleanup}"));
            }
            return response;
        }
    };
    if core_exited {
        let (code, message) = classify_active_exit(&stderr_snapshot);
        let error = Message::Error {
            version: PROTOCOL_VERSION,
            request_id: start_id,
            code,
            message: message.into(),
        };
        let release =
            release_active_capability(relay.take(), &mut lease, &error, &private_socket).await;
        let revisions = cleanup_lease_revision_state(args);
        release?;
        revisions?;
        return Ok(outcome);
    }
    let (code, signal) = exit_status_fields(&status, cause);
    let exited = Message::Exited {
        version: PROTOCOL_VERSION,
        start_request_id: start_id,
        cause_request_id: cause,
        code,
        signal,
    };
    let release =
        release_active_capability(relay.take(), &mut lease, &exited, &private_socket).await;
    let revisions = cleanup_lease_revision_state(args);
    match release {
        Ok(()) => {}
        Err(error)
            if cause.is_none()
                && !error.contains("failed to remove private controller endpoint")
                && !error.contains("controller relay") =>
        {
            log::warn!("lease capability was already gone after root cleanup: {error}");
        }
        Err(error) => return Err(error),
    }
    revisions?;
    Ok(outcome)
}

pub(crate) fn active_failure_notification(
    start_id: u64,
    error: &str,
    status: &std::process::ExitStatus,
) -> Message {
    if error.contains("controller relay") {
        Message::Error {
            version: PROTOCOL_VERSION,
            request_id: start_id,
            code: ErrorCode::LifecycleFailed,
            message: RELAY_LIFECYCLE_MESSAGE.into(),
        }
    } else {
        let (code, signal) = exit_status_fields(status, None);
        Message::Exited {
            version: PROTOCOL_VERSION,
            start_request_id: start_id,
            cause_request_id: None,
            code,
            signal,
        }
    }
}

fn cleanup_is_uncertain(error: &str) -> bool {
    error.contains(CANDIDATE_CLEANUP_UNCERTAIN) || error.contains(VALIDATOR_CLEANUP_UNCERTAIN)
}

pub(crate) fn classify_reload_failure(error: String) -> Result<(ErrorCode, String), String> {
    if cleanup_is_uncertain(&error) || error.contains(RELOAD_COMMIT_UNCERTAIN) {
        Err(error)
    } else if error.contains(VALIDATION_REJECTED) {
        Ok((
            ErrorCode::ValidationFailed,
            "Mihomo rejected the privileged runtime configuration".into(),
        ))
    } else {
        Ok((ErrorCode::LifecycleFailed, error))
    }
}

fn exit_status_fields(
    status: &std::process::ExitStatus,
    cause: Option<u64>,
) -> (Option<i32>, Option<i32>) {
    if cause.is_some() {
        (Some(0), None)
    } else if status.signal().is_some() {
        (None, status.signal())
    } else {
        (Some(status.code().unwrap_or(1)), None)
    }
}

pub(crate) async fn release_relay_after_ack<F>(
    relay: Option<RelayHandle>,
    acknowledgement: F,
) -> Result<(), String>
where
    F: Future<Output = Result<(), String>>,
{
    let acknowledgement = acknowledgement.await;
    let relay = match relay {
        Some(relay) => relay.stop().await,
        None => Ok(()),
    };
    acknowledgement?;
    relay
}

pub(crate) async fn release_active_capability(
    relay: Option<RelayHandle>,
    lease: &mut BufReader<UnixStream>,
    exited: &Message,
    private_socket: &Path,
) -> Result<(), String> {
    let mut failures = Vec::new();
    if let Err(error) = write_message(lease.get_mut(), exited).await {
        failures.push(error);
    }
    if let Err(error) = wait_for_capability_release(lease).await {
        failures.push(error);
    }
    // The public bearer may only be used to spoof a response during this bounded wait.
    // Root is already reaped, the private endpoint is unlinked before the port is released,
    // and every later start uses a new generation secret.
    if let Err(error) = remove_private_controller_socket(private_socket) {
        failures.push(error);
    }
    if let Some(relay) = relay {
        if let Err(error) = relay.stop().await {
            failures.push(error);
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("; "))
    }
}

async fn wait_for_capability_release(lease: &mut BufReader<UnixStream>) -> Result<(), String> {
    let mut byte = [0_u8; 1];
    match timeout(CAPABILITY_RELEASE_TIMEOUT, lease.read(&mut byte)).await {
        Ok(Ok(0)) => Ok(()),
        Ok(Ok(_)) => Err("TUN lease sent data after Exited capability release".into()),
        Ok(Err(error)) => Err(format!(
            "failed while waiting for TUN lease capability release: {error}"
        )),
        Err(_) => Err("TUN lease capability release timed out".into()),
    }
}

fn remove_private_controller_socket(socket: &Path) -> Result<(), String> {
    match fs::remove_file(socket) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!(
            "failed to remove private controller endpoint: {error}"
        )),
    }
}

pub(crate) fn cleanup_lease_revision_state(args: &SupervisorArgs) -> Result<(), String> {
    let marker = args.privileged_runtime_dir.join("active-revision");
    let revisions = args.privileged_data_dir.join("revisions");
    let mut failures = Vec::new();
    match fs::remove_file(&marker) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => failures.push(format!("failed to remove active revision marker: {error}")),
    }
    match fs::remove_dir_all(&revisions) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => failures.push(format!("failed to remove lease revision trees: {error}")),
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("; "))
    }
}

async fn send_start_error(
    lease: &mut BufReader<UnixStream>,
    start_id: u64,
    code: ErrorCode,
    message: &'static str,
) -> Result<ActiveOutcome, String> {
    write_error(lease.get_mut(), start_id, code, message).await?;
    Ok(ActiveOutcome::Continue)
}

pub(crate) fn classify_spawn_failure(error: &str) -> (ErrorCode, &'static str) {
    let normalized = error.to_ascii_lowercase();
    if normalized.contains("permission denied") || normalized.contains("operation not permitted") {
        (
            ErrorCode::PermissionDenied,
            "privileged Mihomo lacks a required system permission",
        )
    } else {
        (
            ErrorCode::SpawnFailed,
            "privileged Mihomo process could not be started",
        )
    }
}

pub(crate) fn classify_readiness_failure(error: &str, stderr: &[u8]) -> (ErrorCode, &'static str) {
    let stderr = String::from_utf8_lossy(stderr).to_ascii_lowercase();
    if stderr.contains("permission denied") || stderr.contains("operation not permitted") {
        (
            ErrorCode::PermissionDenied,
            "privileged Mihomo lacks a required system permission",
        )
    } else if error.contains("exited before private health") {
        (
            ErrorCode::EarlyExit,
            "privileged Mihomo exited before becoming ready",
        )
    } else {
        (
            ErrorCode::LifecycleFailed,
            "privileged Mihomo did not become ready",
        )
    }
}

pub(crate) fn classify_active_exit(stderr: &[u8]) -> (ErrorCode, &'static str) {
    let stderr = String::from_utf8_lossy(stderr).to_ascii_lowercase();
    if stderr.contains("permission denied") || stderr.contains("operation not permitted") {
        (
            ErrorCode::PermissionDenied,
            "privileged Mihomo lost a required system permission",
        )
    } else {
        (
            ErrorCode::EarlyExit,
            "privileged Mihomo exited unexpectedly",
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RootValidationFailure {
    Rejected(String),
    CleanupUncertain(String),
}

pub(crate) type RootValidationFuture<'a> =
    Pin<Box<dyn Future<Output = Result<(), RootValidationFailure>> + Send + 'a>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RootReloadFailure {
    Rejected(String),
    CommittedUnknown(String),
}

pub(crate) type RootStepFuture<'a> =
    Pin<Box<dyn Future<Output = Result<(), RootReloadFailure>> + Send + 'a>>;

pub(crate) trait RootConfigValidator: Send + Sync {
    fn validate<'a>(&'a self, args: &'a SupervisorArgs, path: &'a Path)
        -> RootValidationFuture<'a>;
}

pub(crate) trait RootConfigReloader: Send + Sync {
    fn reload<'a>(
        &'a self,
        controller: &'a super::assets::ElevatedController,
        path: &'a Path,
    ) -> RootStepFuture<'a>;
}

pub(crate) struct FixedRootValidator;
impl RootConfigValidator for FixedRootValidator {
    fn validate<'a>(
        &'a self,
        args: &'a SupervisorArgs,
        path: &'a Path,
    ) -> RootValidationFuture<'a> {
        Box::pin(validate_root_config(args, path))
    }
}

pub(crate) struct BearerRootReloader {
    pub(crate) socket: PathBuf,
}
impl RootConfigReloader for BearerRootReloader {
    fn reload<'a>(
        &'a self,
        controller: &'a super::assets::ElevatedController,
        path: &'a Path,
    ) -> RootStepFuture<'a> {
        Box::pin(reload_root_config(&self.socket, controller, path))
    }
}

#[derive(Debug)]
pub(crate) struct ActivatedRevision {
    pub(crate) revision: u64,
    pub(crate) root: PathBuf,
    pub(crate) post_commit_error: Option<String>,
}

pub(crate) async fn apply_root_reload(
    args: &SupervisorArgs,
    config: &str,
    next_revision: u64,
    active_controller: &super::assets::ElevatedController,
    private_socket: &Path,
    validator: &dyn RootConfigValidator,
    reloader: &dyn RootConfigReloader,
) -> Result<ActivatedRevision, String> {
    let (private_config, candidate_controller) = private_runtime_config(config, private_socket)?;
    if &candidate_controller != active_controller {
        return Err("controller identity cannot change during reload".into());
    }
    let candidate = stage_root_config(args, &private_config, next_revision)?;
    if let Err(error) = validator.validate(args, &candidate.path).await {
        return match finish_validation_failure(error, discard_root_candidate(&candidate)) {
            Ok(rejected) => Err(format!("{VALIDATION_REJECTED}: {rejected}")),
            Err(fatal) => Err(fatal),
        };
    }
    if let Err(failure) = reloader.reload(active_controller, &candidate.path).await {
        return match failure {
            RootReloadFailure::Rejected(error) => {
                if let Err(cleanup) = discard_root_candidate(&candidate) {
                    Err(format!("{error}; {CANDIDATE_CLEANUP_UNCERTAIN}: {cleanup}"))
                } else {
                    Err(error)
                }
            }
            RootReloadFailure::CommittedUnknown(error) => Err(format!(
                "{RELOAD_COMMIT_UNCERTAIN}: {error}; candidate revision {} retained until root Mihomo is reaped",
                candidate.revision
            )),
        };
    }

    let post_commit_error = activate_root_config(args, &candidate).err();
    Ok(ActivatedRevision {
        revision: candidate.revision,
        root: candidate.root,
        post_commit_error,
    })
}

pub(crate) fn advance_revision(
    active_root: &mut PathBuf,
    previous_root: &mut Option<PathBuf>,
    activated: ActivatedRevision,
) -> (u64, Option<String>) {
    let ActivatedRevision {
        revision,
        root,
        post_commit_error,
    } = activated;
    let old_active = std::mem::replace(active_root, root);
    let older = previous_root.replace(old_active);
    let mut failures = post_commit_error.into_iter().collect::<Vec<_>>();
    if let Some(older) = older {
        if let Err(error) = fs::remove_dir_all(&older) {
            failures.push(format!(
                "failed to retire old TUN revision {}: {error}",
                older.display()
            ));
        }
    }
    let error = (!failures.is_empty()).then(|| failures.join("; "));
    (revision, error)
}
// Keep independently owned process and transport handles explicit at this boundary.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn drive_active_lease(
    args: &SupervisorArgs,
    control: &mut BufReader<UnixStream>,
    lease: &mut BufReader<UnixStream>,
    child: &mut Child,
    _pgid: i32,
    start_id: u64,
    initial_revision: u64,
    controller: &super::assets::ElevatedController,
    mut active_root: PathBuf,
    private_socket: &Path,
    relay: &mut RelayHandle,
) -> Result<(ActiveOutcome, Option<u64>, bool), String> {
    write_message(
        lease.get_mut(),
        &Message::Started {
            version: PROTOCOL_VERSION,
            request_id: start_id,
            core_pid: child.id().unwrap_or(1),
            runtime_revision: initial_revision,
        },
    )
    .await?;
    let mut revision = initial_revision;
    let mut ticker = interval(Duration::from_millis(100));
    let mut previous_root: Option<PathBuf> = None;
    loop {
        tokio::select! {
            request = protocol::read(control) => match request {
                Ok(Message::Reload { request_id, config, expected_revision, .. }) if expected_revision == revision => {
                    let reloader = BearerRootReloader {
                        socket: private_socket.to_path_buf(),
                    };
                    match apply_root_reload(
                        args, &config, revision + 1, controller,
                        private_socket, &FixedRootValidator, &reloader,
                    ).await {
                        Ok(activated) => {
                            let (actual_revision, post_commit_error) =
                                advance_revision(&mut active_root, &mut previous_root, activated);
                            revision = actual_revision;
                            if let Some(error) = post_commit_error {
                                return Err(format!(
                                    "reload committed at revision {revision} but post-commit cleanup failed: {error}"
                                ));
                            }
                            write_message(control.get_mut(), &Message::Reloaded {
                                version: PROTOCOL_VERSION, request_id, runtime_revision: revision,
                            }).await?;
                        }
                        Err(error) => {
                            match classify_reload_failure(error) {
                                Err(fatal) => return Err(fatal),
                                Ok((code, message)) => {
                                    write_error(control.get_mut(), request_id, code, &message).await?;
                                }
                            }
                        }
                    }
                }
                Ok(Message::Reload { request_id, .. }) => {
                    write_error(control.get_mut(), request_id, ErrorCode::RevisionConflict, "root runtime revision conflict").await?;
                }
                Ok(Message::SetDns { request_id, service, servers, .. }) => {
                    handle_set_dns(control.get_mut(), request_id, service, servers).await?;
                }
                Ok(Message::Stop { request_id, .. }) => return Ok((ActiveOutcome::Continue, Some(request_id), false)),
                Ok(Message::Shutdown { request_id, .. }) => return Ok((ActiveOutcome::Shutdown, Some(request_id), false)),
                Ok(message) => write_error(control.get_mut(), request_id(&message), ErrorCode::Busy, "one privileged lease is active").await?,
                Err(_) => return Ok((ActiveOutcome::Shutdown, None, false)),
            },
            request = protocol::read(&mut *lease) => match request {
                Ok(Message::Stop { request_id, .. }) => return Ok((ActiveOutcome::Continue, Some(request_id), false)),
                Ok(message) => write_error(lease.get_mut(), request_id(&message), ErrorCode::InvalidRequest, "lease accepts only stop after start").await?,
                Err(_) => return Ok((ActiveOutcome::Continue, None, false)),
            },
            relay_result = relay.wait() => {
                relay_result?;
                return Err("controller relay exited unexpectedly".into())
            },
            _ = ticker.tick() => {
                if !process_exists(args.app_pid) { return Ok((ActiveOutcome::Shutdown, None, false)) }
                if child.try_wait().map_err(|error| format!("failed to inspect root Mihomo: {error}"))?.is_some() {
                    return Ok((ActiveOutcome::Continue, None, true))
                }
            }
        }
    }
}
fn private_runtime_config(
    config: &str,
    socket: &Path,
) -> Result<(String, super::assets::ElevatedController), String> {
    let controller = elevated_controller(config)?;
    let mut value: serde_yaml::Value = serde_yaml::from_str(config)
        .map_err(|error| format!("invalid elevated runtime YAML: {error}"))?;
    let object = value
        .as_mapping_mut()
        .ok_or_else(|| "elevated runtime configuration must be a mapping".to_string())?;
    for key in [
        "external-controller",
        "external-controller-tls",
        "external-controller-pipe",
        "external-controller-unix",
    ] {
        object.remove(serde_yaml::Value::String(key.into()));
    }
    object.insert(
        serde_yaml::Value::String("external-controller-unix".into()),
        serde_yaml::Value::String(socket.to_string_lossy().to_string()),
    );
    let serialized = serde_yaml::to_string(&value)
        .map_err(|error| format!("failed to serialize private controller runtime: {error}"))?;
    Ok((serialized, controller))
}

pub(crate) fn pre_active_outcome(
    args: &SupervisorArgs,
    control: &BufReader<UnixStream>,
    lease: &BufReader<UnixStream>,
) -> Result<Option<ActiveOutcome>, String> {
    if !process_exists(args.app_pid) || socket_peer_closed(control.get_ref())? {
        return Ok(Some(ActiveOutcome::Shutdown));
    }
    if socket_peer_closed(lease.get_ref())? {
        return Ok(Some(ActiveOutcome::Continue));
    }
    Ok(None)
}

pub(crate) fn socket_peer_closed(stream: &UnixStream) -> Result<bool, String> {
    let mut byte = [0_u8; 1];
    let read = unsafe {
        libc::recv(
            stream.as_raw_fd(),
            byte.as_mut_ptr().cast(),
            byte.len(),
            libc::MSG_PEEK | libc::MSG_DONTWAIT,
        )
    };
    if read == 0 {
        return Ok(true);
    }
    if read > 0 {
        return Ok(false);
    }
    let error = std::io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::EAGAIN) => Ok(false),
        #[cfg(not(target_os = "macos"))]
        Some(libc::EWOULDBLOCK) => Ok(false),
        Some(libc::EINTR) => Ok(false),
        _ => Err(format!("failed to inspect pre-active peer: {error}")),
    }
}

async fn wait_for_pre_active_abort(
    args: &SupervisorArgs,
    control: &BufReader<UnixStream>,
    lease: &BufReader<UnixStream>,
) -> Result<ActiveOutcome, String> {
    loop {
        if let Some(outcome) = pre_active_outcome(args, control, lease)? {
            return Ok(outcome);
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn wait_for_child_exit(child: &mut Child) -> Result<std::process::ExitStatus, String> {
    loop {
        if let Some(status) = child
            .try_wait()
            .map_err(|error| format!("failed to inspect root Mihomo during health: {error}"))?
        {
            return Ok(status);
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn private_controller_socket(args: &SupervisorArgs) -> Result<PathBuf, String> {
    let parent = fs::symlink_metadata(&args.privileged_data_dir)
        .map_err(|error| format!("failed to inspect private controller parent: {error}"))?;
    if parent.file_type().is_symlink()
        || !parent.is_dir()
        || parent.uid() != 0
        || parent.permissions().mode() & 0o077 != 0
    {
        return Err("private controller parent is not a root-owned 0700 directory".into());
    }
    let socket = args.privileged_data_dir.join("c");
    let bytes = socket.as_os_str().as_encoded_bytes();
    let capacity = unsafe { std::mem::zeroed::<libc::sockaddr_un>() }
        .sun_path
        .len();
    if bytes.is_empty() || bytes.contains(&0) || bytes.len() >= capacity {
        return Err("private controller socket path exceeds the fixed Unix socket bound".into());
    }
    Ok(socket)
}

async fn reap_group_before_release(child: &mut Child, pgid: i32) -> std::process::ExitStatus {
    loop {
        match terminate_group_and_reap(child, pgid).await {
            Ok(status) => return status,
            Err(error) => {
                log::error!(
                    "root Mihomo cleanup is unconfirmed; keeping controller port pinned: {error}"
                );
                signal_group(pgid, libc::SIGKILL);
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

async fn wait_for_private_health(
    socket: &Path,
    secret: &str,
    child: &mut Child,
    args: &SupervisorArgs,
    control: &BufReader<UnixStream>,
    lease: &BufReader<UnixStream>,
) -> Result<(), ReadinessFailure> {
    let readiness = timeout(PRIVATE_HEALTH_TIMEOUT, async {
        loop {
            tokio::select! {
                abort = wait_for_pre_active_abort(args, control, lease) => {
                    return match abort {
                        Ok(outcome) => Err(ReadinessFailure::Cancelled(outcome)),
                        Err(error) => Err(ReadinessFailure::Failed(error)),
                    };
                }
                status = wait_for_child_exit(child) => {
                    return match status {
                        Ok(status) => Err(ReadinessFailure::Failed(format!(
                            "privileged Mihomo exited before private health with status {status}"
                        ))),
                        Err(error) => Err(ReadinessFailure::Failed(error)),
                    };
                }
                response = private_controller::request(socket, "GET", "/version", secret, None) => {
                    if let Ok((status, body)) = response {
                        if status == 200
                            && serde_json::from_slice::<serde_json::Value>(&body)
                                .ok()
                                .and_then(|value| {
                                    value
                                        .get("version")
                                        .and_then(|value| value.as_str())
                                        .map(str::to_owned)
                                })
                                .is_some_and(|version| !version.is_empty())
                        {
                            return Ok(());
                        }
                    }
                }
            }
            tokio::select! {
                abort = wait_for_pre_active_abort(args, control, lease) => {
                    return match abort {
                        Ok(outcome) => Err(ReadinessFailure::Cancelled(outcome)),
                        Err(error) => Err(ReadinessFailure::Failed(error)),
                    };
                }
                status = wait_for_child_exit(child) => {
                    return match status {
                        Ok(status) => Err(ReadinessFailure::Failed(format!(
                            "privileged Mihomo exited before private health with status {status}"
                        ))),
                        Err(error) => Err(ReadinessFailure::Failed(error)),
                    };
                }
                _ = tokio::time::sleep(PRIVATE_HEALTH_RETRY_INTERVAL) => {}
            }
        }
    })
    .await;
    match readiness {
        Ok(result) => result,
        Err(_) => Err(ReadinessFailure::Failed(
            "privileged Mihomo private controller readiness timed out".into(),
        )),
    }
}
fn spawn_root_core(args: &SupervisorArgs, config: &Path) -> Result<Child, String> {
    let mut command = Command::new(&args.mihomo_executable);
    command
        .arg("-d")
        .arg(&args.privileged_data_dir)
        .arg("-f")
        .arg(config)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    unsafe {
        command.pre_exec(|| {
            if libc::setpgid(0, 0) == -1 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
    command
        .spawn()
        .map_err(|error| format!("failed to start privileged Mihomo: {error}"))
}

pub(crate) async fn reload_root_config(
    socket: &Path,
    controller: &super::assets::ElevatedController,
    candidate: &Path,
) -> Result<(), RootReloadFailure> {
    let (status, _) = private_controller::request(
        socket,
        "PUT",
        "/configs",
        &controller.secret,
        Some(&serde_json::json!({ "path": candidate.display().to_string() })),
    )
    .await
    .map_err(|failure| match failure {
        private_controller::RequestFailure::NotCommitted(error) => {
            RootReloadFailure::Rejected(error)
        }
        private_controller::RequestFailure::CommittedUnknown(error) => {
            RootReloadFailure::CommittedUnknown(error)
        }
    })?;
    if (200..300).contains(&status) {
        Ok(())
    } else {
        Err(RootReloadFailure::Rejected(format!(
            "privileged runtime reload returned HTTP {}",
            status
        )))
    }
}
pub(crate) fn finish_validation_failure(
    validation: RootValidationFailure,
    candidate_cleanup: Result<(), String>,
) -> Result<String, String> {
    let (message, fatal) = match validation {
        RootValidationFailure::Rejected(message) => (message, false),
        RootValidationFailure::CleanupUncertain(message) => (message, true),
    };
    let candidate_cleanup = candidate_cleanup.err();
    if fatal || candidate_cleanup.is_some() {
        let mut combined = if fatal {
            format!("{VALIDATOR_CLEANUP_UNCERTAIN}: {message}")
        } else {
            message
        };
        if let Some(cleanup) = candidate_cleanup {
            combined.push_str(&format!("; {CANDIDATE_CLEANUP_UNCERTAIN}: {cleanup}"));
        }
        Err(combined)
    } else {
        Ok(message)
    }
}

async fn validate_root_config(
    args: &SupervisorArgs,
    config: &Path,
) -> Result<(), RootValidationFailure> {
    let mut command = Command::new(&args.mihomo_executable);
    command
        .arg("-t")
        .arg("-d")
        .arg(&args.privileged_data_dir)
        .arg("-f")
        .arg(config)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    unsafe {
        command.pre_exec(|| {
            if libc::setpgid(0, 0) == -1 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
    let mut child = command.spawn().map_err(|error| {
        RootValidationFailure::Rejected(format!("failed to validate root runtime: {error}"))
    })?;
    let pgid = require_child_pgid(&mut child, "root validation")
        .await
        .map_err(RootValidationFailure::CleanupUncertain)?;
    match timeout(VALIDATION_TIMEOUT, child.wait()).await {
        Ok(Ok(status)) => {
            terminate_descendants_after_leader(pgid)
                .await
                .map_err(RootValidationFailure::CleanupUncertain)?;
            if status.success() {
                Ok(())
            } else {
                Err(RootValidationFailure::Rejected(
                    "Mihomo rejected the privileged runtime configuration".into(),
                ))
            }
        }
        Ok(Err(wait_error)) => {
            let cleanup = terminate_group_and_reap(&mut child, pgid).await;
            match cleanup {
                Ok(_) => Err(RootValidationFailure::Rejected(format!(
                    "failed while validating privileged runtime: {wait_error}"
                ))),
                Err(cleanup) => Err(RootValidationFailure::CleanupUncertain(format!(
                    "failed while validating privileged runtime: {wait_error}; cleanup failed: {cleanup}"
                ))),
            }
        }
        Err(_) => {
            terminate_group_and_reap(&mut child, pgid)
                .await
                .map_err(RootValidationFailure::CleanupUncertain)?;
            Err(RootValidationFailure::Rejected(
                "privileged runtime validation timed out".into(),
            ))
        }
    }
}

async fn require_child_pgid(child: &mut Child, label: &str) -> Result<i32, String> {
    if let Some(pgid) = child.id().map(|pid| pid as i32).filter(|pid| *pid > 1) {
        return Ok(pgid);
    }
    let kill = child
        .start_kill()
        .map_err(|error| format!("failed to kill invalid {label} child: {error}"));
    let reap = child
        .wait()
        .await
        .map_err(|error| format!("failed to reap invalid {label} child: {error}"));
    match (kill, reap) {
        (Ok(()), Ok(_)) => Err(format!("{label} returned an invalid process group id")),
        (Err(kill), Ok(_)) => Err(kill),
        (Ok(()), Err(reap)) => Err(reap),
        (Err(kill), Err(reap)) => Err(format!("{kill}; {reap}")),
    }
}

pub(crate) async fn terminate_descendants_after_leader(pgid: i32) -> Result<(), String> {
    if !process_group_exists(pgid)? {
        return Ok(());
    }
    signal_group(pgid, libc::SIGTERM);
    let deadline = tokio::time::Instant::now() + CORE_TERM_TIMEOUT;
    while tokio::time::Instant::now() < deadline {
        if !process_group_exists(pgid)? {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    signal_group(pgid, libc::SIGKILL);
    wait_for_group_gone(pgid).await
}

pub(crate) async fn terminate_group_and_reap(
    child: &mut Child,
    pgid: i32,
) -> Result<std::process::ExitStatus, String> {
    if pgid <= 1 {
        return Err("refused to clean up an invalid Mihomo process group".into());
    }
    signal_group(pgid, libc::SIGTERM);
    let deadline = tokio::time::Instant::now() + CORE_TERM_TIMEOUT;
    let mut status = None;
    loop {
        if status.is_none() {
            status = child
                .try_wait()
                .map_err(|error| format!("failed to reap root Mihomo leader: {error}"))?;
        }
        if let Some(status) = status {
            if !process_group_exists(pgid)? {
                return Ok(status);
            }
        }
        if tokio::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    if process_group_exists(pgid)? {
        signal_group(pgid, libc::SIGKILL);
    }
    if status.is_none() {
        status = Some(
            timeout(CORE_KILL_TIMEOUT, child.wait())
                .await
                .map_err(|_| "root Mihomo leader did not reap after SIGKILL".to_string())?
                .map_err(|error| {
                    format!("failed to reap root Mihomo leader after SIGKILL: {error}")
                })?,
        );
    }
    wait_for_group_gone(pgid).await?;
    Ok(status.expect("leader status is assigned on every successful cleanup path"))
}

async fn wait_for_group_gone(pgid: i32) -> Result<(), String> {
    let deadline = tokio::time::Instant::now() + CORE_KILL_TIMEOUT;
    loop {
        if !process_group_exists(pgid)? {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(format!("root Mihomo process group {pgid} survived cleanup"));
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn process_group_exists(pgid: i32) -> Result<bool, String> {
    if pgid <= 1 {
        return Err("invalid Mihomo process group id".into());
    }
    if unsafe { libc::kill(-pgid, 0) } == 0 {
        return Ok(true);
    }
    let error = std::io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::ESRCH) => Ok(false),
        Some(libc::EPERM) => Ok(true),
        _ => Err(format!(
            "failed to inspect root Mihomo process group: {error}"
        )),
    }
}

fn signal_group(pgid: i32, signal: i32) {
    if pgid <= 1 {
        return;
    }
    if unsafe { libc::kill(-pgid, signal) } == -1 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::ESRCH) {
            log::warn!("failed to signal root Mihomo process group: {error}")
        }
    }
}

async fn capture_stderr<R: AsyncRead + Unpin>(reader: &mut R, ring: Arc<StdMutex<VecDeque<u8>>>) {
    let mut buffer = [0_u8; 1024];
    while let Ok(read) = reader.read(&mut buffer).await {
        if read == 0 {
            break;
        }
        if let Ok(mut ring) = ring.lock() {
            for byte in &buffer[..read] {
                if ring.len() == MAX_STDERR_BYTES {
                    ring.pop_front();
                }
                ring.push_back(*byte);
            }
        }
    }
}

async fn write_message(stream: &mut UnixStream, message: &Message) -> Result<(), String> {
    stream
        .write_all(&protocol::encode(message)?)
        .await
        .map_err(|error| format!("failed to write TUN protocol frame: {error}"))
}
async fn write_error(
    stream: &mut UnixStream,
    id: u64,
    code: ErrorCode,
    message: &str,
) -> Result<(), String> {
    write_message(
        stream,
        &Message::Error {
            version: PROTOCOL_VERSION,
            request_id: id.max(1),
            code,
            message: message.chars().take(512).collect(),
        },
    )
    .await
}

async fn handle_set_dns(
    control: &mut UnixStream,
    request_id: u64,
    service: String,
    servers: Vec<String>,
) -> Result<(), String> {
    let list_output = match timeout(
        DNS_OPERATION_TIMEOUT,
        Command::new("/usr/sbin/networksetup")
            .arg("-listnetworkserviceorder")
            .output(),
    )
    .await
    {
        Ok(Ok(output)) if output.status.success() => output,
        Ok(Ok(output)) => {
            write_error(
                control,
                request_id,
                ErrorCode::LifecycleFailed,
                &format!(
                    "failed to enumerate active network services: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                ),
            )
            .await?;
            return Ok(());
        }
        Ok(Err(error)) => {
            write_error(
                control,
                request_id,
                ErrorCode::LifecycleFailed,
                &format!("failed to enumerate active network services: {error}"),
            )
            .await?;
            return Ok(());
        }
        Err(_) => {
            write_error(
                control,
                request_id,
                ErrorCode::LifecycleFailed,
                "active network service enumeration timed out",
            )
            .await?;
            return Ok(());
        }
    };
    let active_services =
        parse_active_network_services(&String::from_utf8_lossy(&list_output.stdout));
    if !active_services.iter().any(|active| active == &service) {
        write_error(
            control,
            request_id,
            ErrorCode::ValidationFailed,
            "restricted DNS target is not an active network service",
        )
        .await?;
        return Ok(());
    }

    let mut command = Command::new("/usr/sbin/networksetup");
    command.arg("-setdnsservers").arg(&service);
    if servers.is_empty() {
        command.arg("empty");
    } else {
        command.args(&servers);
    }
    let output = match timeout(DNS_OPERATION_TIMEOUT, command.output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(error)) => {
            write_error(
                control,
                request_id,
                ErrorCode::LifecycleFailed,
                &format!("restricted DNS operation failed to start: {error}"),
            )
            .await?;
            return Ok(());
        }
        Err(_) => {
            write_error(
                control,
                request_id,
                ErrorCode::LifecycleFailed,
                "restricted DNS operation timed out",
            )
            .await?;
            return Ok(());
        }
    };
    if !output.status.success() {
        write_error(
            control,
            request_id,
            ErrorCode::LifecycleFailed,
            &format!(
                "restricted DNS operation failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        )
        .await?;
        return Ok(());
    }
    write_message(
        control,
        &Message::DnsSet {
            version: PROTOCOL_VERSION,
            request_id,
        },
    )
    .await
}

pub(crate) fn parse_active_network_services(output: &str) -> Vec<String> {
    let mut services = Vec::new();
    let mut candidate = None;
    for line in output.lines() {
        let line = line.trim();
        if line.starts_with('(') && line.contains(')') && !line.starts_with("(Hardware") {
            candidate = line.split_once(')').and_then(|(_, service)| {
                let service = service.trim();
                (!service.is_empty() && !service.starts_with('*')).then(|| service.to_string())
            });
            continue;
        }
        if line.contains("Device:") {
            if let Some(service) = candidate.take() {
                if line
                    .split("Device:")
                    .nth(1)
                    .is_some_and(|device| !device.trim().is_empty())
                {
                    services.push(service);
                }
            }
        }
    }
    services.sort();
    services.dedup();
    services
}
fn request_id(message: &Message) -> u64 {
    match message {
        Message::Hello { request_id, .. }
        | Message::Start { request_id, .. }
        | Message::Started { request_id, .. }
        | Message::Reload { request_id, .. }
        | Message::Reloaded { request_id, .. }
        | Message::PrepareLease { request_id, .. }
        | Message::LeasePrepared { request_id, .. }
        | Message::SetDns { request_id, .. }
        | Message::DnsSet { request_id, .. }
        | Message::Stop { request_id, .. }
        | Message::Shutdown { request_id, .. }
        | Message::Error { request_id, .. } => *request_id,
        Message::Exited {
            start_request_id, ..
        } => *start_request_id,
    }
}
fn process_exists(pid: u32) -> bool {
    if !(2..=i32::MAX as u32).contains(&pid) {
        return false;
    }
    (unsafe { libc::kill(pid as i32, 0) }) == 0
        || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}
fn random_token() -> Result<String, String> {
    let mut bytes = [0_u8; 32];
    getrandom::getrandom(&mut bytes)
        .map_err(|error| format!("failed to create lease token: {error}"))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn ensure_root_base() -> Result<(), String> {
    let base = Path::new(ROOT_RUN_BASE);
    match fs::symlink_metadata(base) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink()
                || !metadata.is_dir()
                || metadata.uid() != 0
                || metadata.permissions().mode() & 0o022 != 0
            {
                return Err("fixed root run base is unsafe".into());
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir(base)
                .map_err(|error| format!("failed to create fixed root run base: {error}"))?;
            fs::set_permissions(base, fs::Permissions::from_mode(0o711))
                .map_err(|error| error.to_string())?;
        }
        Err(error) => return Err(format!("failed to inspect fixed root run base: {error}")),
    }
    Ok(())
}

fn copy_verified_sidecar(args: &SupervisorArgs) -> Result<PathBuf, String> {
    let mut source = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(&args.mihomo_executable)
        .map_err(|error| format!("failed to securely open packaged Mihomo: {error}"))?;
    let metadata = source.metadata().map_err(|error| error.to_string())?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o022 != 0 {
        return Err("packaged Mihomo changed before privileged copy".into());
    }
    let bytes = read_fixed_sidecar(&mut source, metadata.len(), MAX_MIHOMO_SIDECAR_BYTES)?;
    let digest = format!("{:x}", Sha256::digest(&bytes));
    if digest != EXPECTED_MIHOMO_SHA256 {
        return Err("packaged Mihomo hash changed before privileged copy".into());
    }
    let destination = args.privileged_data_dir.join("mihomo-session");
    let mut copied = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o500)
        .open(&destination)
        .map_err(|error| format!("failed to create root-owned Mihomo copy: {error}"))?;
    copied
        .write_all(&bytes)
        .map_err(|error| error.to_string())?;
    copied.sync_all().map_err(|error| error.to_string())?;
    drop(copied);
    if sha256_fixed_file(&destination, MAX_MIHOMO_SIDECAR_BYTES)? != EXPECTED_MIHOMO_SHA256 {
        let _ = fs::remove_file(&destination);
        return Err("root-owned Mihomo copy failed hash verification".into());
    }
    Ok(destination)
}

pub(crate) fn read_fixed_sidecar<R: Read>(
    reader: R,
    metadata_len: u64,
    maximum: u64,
) -> Result<Vec<u8>, String> {
    if metadata_len == 0 || metadata_len > maximum {
        return Err("packaged Mihomo exceeds the fixed privileged copy bound".into());
    }
    let mut bytes = Vec::with_capacity(metadata_len as usize);
    reader
        .take(metadata_len + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("failed to read packaged Mihomo: {error}"))?;
    if bytes.len() as u64 != metadata_len {
        return Err("packaged Mihomo changed size during privileged copy".into());
    }
    Ok(bytes)
}
fn validate_fixed_binaries(args: &SupervisorArgs) -> Result<(), String> {
    let current = std::env::current_exe()
        .and_then(|path| path.canonicalize())
        .map_err(|error| format!("failed to revalidate supervisor executable: {error}"))?;
    validate_executable(&current)?;
    validate_executable(&args.mihomo_executable)?;
    let verifier = MacCodeSignatureVerifier;
    for (label, executable) in [
        ("application", current.as_path()),
        ("packaged Mihomo", args.mihomo_executable.as_path()),
    ] {
        match verifier.status(executable)? {
            CodeSignatureStatus::Valid => {}
            CodeSignatureStatus::AdHoc | CodeSignatureStatus::Unsigned => {
                log::warn!(
                    "authorized TUN supervisor revalidated {label} under reduced local trust"
                );
            }
            CodeSignatureStatus::Invalid(error) => {
                return Err(format!(
                    "{label} signature changed across authorization: {error}"
                ));
            }
        }
    }
    if sha256_fixed_file(&args.mihomo_executable, MAX_MIHOMO_SIDECAR_BYTES)?
        != EXPECTED_MIHOMO_SHA256
    {
        return Err("packaged Mihomo hash changed across authorization".into());
    }
    let source = args
        .source_data_dir
        .canonicalize()
        .map_err(|error| format!("failed to revalidate source data: {error}"))?;
    if source != args.source_data_dir || !source.is_dir() {
        return Err("source data path changed across authorization".into());
    }
    Ok(())
}
fn validate_executable(path: &Path) -> Result<(), String> {
    let metadata = fs::symlink_metadata(path).map_err(|error| error.to_string())?;
    if metadata.file_type().is_symlink()
        || !metadata.is_file()
        || metadata.permissions().mode() & 0o022 != 0
        || metadata.permissions().mode() & 0o111 == 0
    {
        return Err("fixed executable failed supervisor revalidation".into());
    }
    Ok(())
}
pub(crate) fn sha256_fixed_file(path: &Path, maximum: u64) -> Result<String, String> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .map_err(|error| format!("failed to securely open fixed binary: {error}"))?;
    let metadata = file
        .metadata()
        .map_err(|error| format!("failed to inspect fixed binary: {error}"))?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > maximum {
        return Err("fixed binary exceeds the fixed privileged hash bound".into());
    }
    sha256_fixed_reader(&mut file, metadata.len(), maximum)
}

pub(crate) fn sha256_fixed_reader<R: Read>(
    reader: R,
    metadata_len: u64,
    maximum: u64,
) -> Result<String, String> {
    if metadata_len == 0 || metadata_len > maximum {
        return Err("fixed binary exceeds the fixed privileged hash bound".into());
    }
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    let mut reader = reader.take(metadata_len + 1);
    let mut total = 0_u64;
    loop {
        let read = reader
            .read(&mut buffer)
            .map_err(|error| format!("failed to read fixed binary: {error}"))?;
        if read == 0 {
            break;
        }
        total += read as u64;
        hasher.update(&buffer[..read]);
    }
    if total != metadata_len {
        return Err("fixed binary changed size during privileged hash validation".into());
    }
    Ok(format!("{:x}", hasher.finalize()))
}
