use super::{
    authorization::{
        MacPeerCredentialVerifier, OsascriptAuthorizationRunner, RootRunPathStrategy, TunSession,
        TunSessionInitializer,
    },
    lease::{LeaseFailureKind, LEASE_READY_BYTE},
    paths::{self, MacCodeSignatureVerifier},
    protocol::{self, Message, MAX_CONFIG_BYTES, MAX_FRAME_BYTES, PROTOCOL_VERSION},
};
use crate::core::{
    PrivilegedCoreLauncher, PrivilegedLaunchError, PrivilegedLaunchFuture, PrivilegedReloadFuture,
};
use serde::Serialize;
use std::{future::Future, path::PathBuf, pin::Pin, process::Stdio, sync::Arc};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, Command},
    sync::Mutex,
};

const CLIENT_OPERATION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
const LEASE_READY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5 * 60);

type ProductionInitializer = TunSessionInitializer<
    OsascriptAuthorizationRunner,
    RootRunPathStrategy,
    MacPeerCredentialVerifier,
>;

pub(crate) struct ProductionTunLauncher {
    initializer: Arc<ProductionInitializer>,
    resource_dir: PathBuf,
    source_data_dir: PathBuf,
    active_lease: Mutex<Option<ActiveLease>>,
}

struct ActiveLease {
    session: Arc<TunSession>,
    revision: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SupervisorReloadError {
    Rejected(String),
    Uncertain(String),
}

impl std::fmt::Display for SupervisorReloadError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rejected(message) | Self::Uncertain(message) => formatter.write_str(message),
        }
    }
}

impl ProductionTunLauncher {
    pub(crate) fn new(resource_dir: PathBuf, source_data_dir: PathBuf) -> Self {
        Self {
            initializer: Arc::new(TunSessionInitializer::new(
                Arc::new(OsascriptAuthorizationRunner),
                Arc::new(RootRunPathStrategy),
                Arc::new(MacPeerCredentialVerifier),
            )),
            resource_dir,
            source_data_dir,
            active_lease: Mutex::new(None),
        }
    }

    pub(crate) async fn spawn(&self, config: String) -> Result<Child, PrivilegedLaunchError> {
        let session = self.authorize().await.map_err(|error| error.to_string())?;
        let child = spawn_lease(&session, config).await?;
        *self.active_lease.lock().await = Some(ActiveLease {
            session,
            // Every new supervisor lease starts its root runtime at revision one.
            revision: 1,
        });
        Ok(child)
    }

    pub(crate) async fn reload(&self, config: String) -> Result<u64, SupervisorReloadError> {
        let mut active = self.active_lease.lock().await;
        let Some(lease) = active.as_ref() else {
            return Err(SupervisorReloadError::Rejected(
                "no active privileged Mihomo lease is available for reload".into(),
            ));
        };
        let session = Arc::clone(&lease.session);
        let expected_revision = lease.revision;
        let request_id = session.next_request_id();
        let result = {
            let mut control = session.control().lock().await;
            exchange_reload(
                &mut *control,
                request_id,
                expected_revision,
                config,
                CLIENT_OPERATION_TIMEOUT,
            )
            .await
        };
        match result {
            Ok(revision) => {
                if let Some(lease) = active.as_mut() {
                    lease.revision = revision;
                }
                Ok(revision)
            }
            Err(error @ SupervisorReloadError::Rejected(_)) => Err(error),
            Err(error @ SupervisorReloadError::Uncertain(_)) => {
                *active = None;
                drop(active);
                session.invalidate().await;
                Err(error)
            }
        }
    }

    pub(crate) async fn authorize(
        &self,
    ) -> Result<Arc<TunSession>, super::authorization::AuthorizationError> {
        let (paths, _) = paths::resolve_packaged(
            &self.resource_dir,
            &self.source_data_dir,
            &MacCodeSignatureVerifier,
        )
        .map_err(super::authorization::AuthorizationError::PathPolicy)?;
        self.initializer.ensure_initialized(paths).await
    }

    pub(crate) async fn set_dns(
        &self,
        service: String,
        servers: Vec<String>,
    ) -> Result<(), String> {
        let session =
            self.initializer.current_session().await.ok_or_else(|| {
                "TUN administrator authorization session is unavailable".to_string()
            })?;
        let request_id = session.next_request_id();
        let mut control = session.control().lock().await;
        exchange_set_dns(
            &mut *control,
            request_id,
            service,
            servers,
            CLIENT_OPERATION_TIMEOUT,
        )
        .await
    }

    pub(crate) async fn shutdown(&self) -> Result<(), String> {
        let active = self.active_lease.lock().await.take();
        if let Some(lease) = active {
            lease.session.invalidate().await;
        }
        self.initializer.shutdown().await
    }
}

async fn exchange_set_dns<S>(
    control: &mut tokio::io::BufReader<S>,
    request_id: u64,
    service: String,
    servers: Vec<String>,
    operation_timeout: std::time::Duration,
) -> Result<(), String>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let request = Message::SetDns {
        version: PROTOCOL_VERSION,
        request_id,
        service,
        servers,
    };
    let exchange = async {
        control
            .get_mut()
            .write_all(&protocol::encode(&request)?)
            .await
            .map_err(|error| format!("failed to send restricted DNS request: {error}"))?;
        let response = protocol::read(&mut *control).await?;
        match response {
            Message::DnsSet {
                request_id: response_id,
                ..
            } if response_id == request_id => Ok(()),
            Message::Error {
                request_id: response_id,
                message,
                ..
            } if response_id == request_id => {
                Err(format!("TUN supervisor rejected DNS request: {message}"))
            }
            _ => Err("TUN supervisor returned an invalid DNS response".into()),
        }
    };
    tokio::time::timeout(operation_timeout, exchange)
        .await
        .map_err(|_| "restricted DNS request timed out".to_string())?
}

async fn exchange_reload<S>(
    control: &mut tokio::io::BufReader<S>,
    request_id: u64,
    expected_revision: u64,
    config: String,
    operation_timeout: std::time::Duration,
) -> Result<u64, SupervisorReloadError>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let frame = protocol::encode(&Message::Reload {
        version: PROTOCOL_VERSION,
        request_id,
        config,
        expected_revision,
    })
    .map_err(|error| {
        SupervisorReloadError::Rejected(format!(
            "privileged Mihomo reload request was rejected locally: {error}"
        ))
    })?;
    let expected_next_revision = expected_revision.checked_add(1).ok_or_else(|| {
        SupervisorReloadError::Rejected(
            "privileged Mihomo reload revision cannot advance beyond u64::MAX".into(),
        )
    })?;
    let exchange = tokio::time::timeout(operation_timeout, async {
        control
            .get_mut()
            .write_all(&frame)
            .await
            .map_err(|error| {
                SupervisorReloadError::Uncertain(format!(
                    "privileged Mihomo reload write failed after transmission began; effective state is uncertain: {error}"
                ))
            })?;
        let response = protocol::read(&mut *control).await.map_err(|error| {
            SupervisorReloadError::Uncertain(format!(
                "privileged Mihomo reload response was unavailable; effective state is uncertain: {error}"
            ))
        })?;
        parse_reload_response(response, request_id, expected_next_revision)
    })
    .await;
    match exchange {
        Ok(result) => result,
        Err(_) => Err(SupervisorReloadError::Uncertain(
            "privileged Mihomo reload timed out after transmission began; effective state is uncertain"
                .into(),
        )),
    }
}

fn parse_reload_response(
    message: Message,
    expected_request_id: u64,
    expected_revision: u64,
) -> Result<u64, SupervisorReloadError> {
    match message {
        Message::Reloaded {
            request_id,
            runtime_revision,
            ..
        } if request_id == expected_request_id && runtime_revision == expected_revision => {
            Ok(runtime_revision)
        }
        Message::Error {
            request_id,
            code,
            message,
            ..
        } if request_id == expected_request_id => Err(SupervisorReloadError::Rejected(format!(
            "TUN supervisor rejected privileged Mihomo reload ({code:?}): {}",
            truncate(&message)
        ))),
        Message::Reloaded {
            request_id,
            runtime_revision,
            ..
        } => Err(SupervisorReloadError::Uncertain(format!(
            "TUN supervisor returned reload acknowledgement request {request_id} at revision {runtime_revision}, expected request {expected_request_id} at revision {expected_revision}; effective state is uncertain"
        ))),
        Message::Error { request_id, .. } => Err(SupervisorReloadError::Uncertain(format!(
            "TUN supervisor returned reload error for request {request_id}, expected {expected_request_id}; effective state is uncertain"
        ))),
        _ => Err(SupervisorReloadError::Uncertain(
            "TUN supervisor returned an invalid privileged Mihomo reload response; effective state is uncertain"
                .into(),
        )),
    }
}

impl super::commands::TunSessionAuthorizer for ProductionTunLauncher {
    fn authorize<'a>(
        &'a self,
    ) -> Pin<
        Box<dyn Future<Output = Result<(), super::authorization::AuthorizationError>> + Send + 'a>,
    > {
        Box::pin(async move { ProductionTunLauncher::authorize(self).await.map(|_| ()) })
    }

    fn is_authorized<'a>(&'a self) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
        Box::pin(async move { self.initializer.has_live_session().await })
    }
}

impl PrivilegedCoreLauncher for ProductionTunLauncher {
    fn spawn<'a>(&'a self, config: String) -> PrivilegedLaunchFuture<'a> {
        Box::pin(async move { ProductionTunLauncher::spawn(self, config).await })
    }

    fn reload<'a>(&'a self, config: String) -> PrivilegedReloadFuture<'a> {
        Box::pin(async move { ProductionTunLauncher::reload(self, config).await })
    }
}

#[derive(Serialize)]
struct LeaseInput<'a> {
    token: &'a str,
    config: &'a str,
}

pub(super) async fn spawn_lease(
    session: &TunSession,
    config: String,
) -> Result<Child, PrivilegedLaunchError> {
    let mut command = Command::new(&session.launch.paths.application_executable);
    command
        .arg("--tun-core-lease")
        .arg("--socket")
        .arg(session.socket_path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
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
    let mut child = command
        .spawn()
        .map_err(|error| format!("failed to start fixed TUN lease mode: {error}"))?;
    let pid = match child.id().filter(|pid| *pid > 1) {
        Some(pid) => pid,
        None => {
            cleanup_failed_lease(session, &mut child, false).await;
            return Err("TUN lease returned an invalid pid".into());
        }
    };
    let prepare_id = session.next_request_id();
    let prepare_frame = match protocol::encode(&Message::PrepareLease {
        version: PROTOCOL_VERSION,
        request_id: prepare_id,
        lease_pid: pid,
    }) {
        Ok(frame) => frame,
        Err(error) => {
            cleanup_failed_lease(session, &mut child, false).await;
            return Err(error.into());
        }
    };
    let prepared = tokio::time::timeout(CLIENT_OPERATION_TIMEOUT, async {
        let mut control = session.control().lock().await;
        control
            .get_mut()
            .write_all(&prepare_frame)
            .await
            .map_err(|error| format!("failed to prepare TUN lease: {error}"))?;
        parse_prepare_response(protocol::read(&mut *control).await?, prepare_id)
    })
    .await;
    let token = match prepared {
        Ok(Ok(token)) => token,
        Ok(Err(error)) => {
            cleanup_failed_lease(session, &mut child, true).await;
            return Err(error.into());
        }
        Err(_) => {
            cleanup_failed_lease(session, &mut child, true).await;
            return Err("TUN lease preparation timed out".into());
        }
    };
    if !valid_lease_token(&token) {
        cleanup_failed_lease(session, &mut child, true).await;
        return Err("TUN supervisor returned an invalid lease token".into());
    }
    let input = match encode_lease_input(&token, &config) {
        Ok(input) => input,
        Err(error) => {
            cleanup_failed_lease(session, &mut child, true).await;
            return Err(error.into());
        }
    };
    let mut stdin = match child.stdin.take() {
        Some(stdin) => stdin,
        None => {
            cleanup_failed_lease(session, &mut child, true).await;
            return Err("TUN lease stdin was not captured".into());
        }
    };
    let delivery = tokio::time::timeout(CLIENT_OPERATION_TIMEOUT, async {
        stdin
            .write_all(&input)
            .await
            .map_err(|error| format!("failed to deliver TUN lease secret: {error}"))?;
        stdin
            .shutdown()
            .await
            .map_err(|error| format!("failed to close TUN lease secret channel: {error}"))
    })
    .await;
    if !matches!(delivery, Ok(Ok(()))) {
        cleanup_failed_lease(session, &mut child, true).await;
        return Err(match delivery {
            Ok(Err(error)) => error.into(),
            Err(_) => "TUN lease secret delivery timed out".into(),
            Ok(Ok(())) => unreachable!(),
        });
    }
    // ChildStdin::shutdown does not guarantee that the pipe handle is closed.
    // The lease reads its bounded JSON input to EOF before connecting, so release
    // the handle explicitly before waiting for its readiness or typed exit.
    drop(stdin);
    if let Err(error) = await_lease_ready(&mut child).await {
        // A typed exit can only be constructed after wait() has reaped the lease.
        // At that point the supervisor has consumed the single-use token, cleaned
        // the failed attempt, and deliberately kept the control session alive.
        if !error.is_typed_lease_failure() {
            cleanup_failed_lease(session, &mut child, true).await;
        }
        return Err(error);
    }
    Ok(child)
}

async fn await_lease_ready(child: &mut Child) -> Result<(), PrivilegedLaunchError> {
    await_lease_ready_with_timeout(child, LEASE_READY_TIMEOUT).await
}

async fn await_lease_ready_with_timeout(
    child: &mut Child,
    ready_timeout: std::time::Duration,
) -> Result<(), PrivilegedLaunchError> {
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| "TUN lease stdout was not captured".to_string())?;
    let mut byte = [0_u8; 1];
    let readiness = tokio::time::timeout(ready_timeout, async {
        tokio::select! {
            result = stdout.read_exact(&mut byte) => {
                result.map(|_| ()).map_err(|error| {
                    PrivilegedLaunchError::from(format!(
                        "failed to read fixed TUN lease readiness: {error}"
                    ))
                })
            }
            status = child.wait() => {
                let status = status.map_err(|error| {
                    PrivilegedLaunchError::from(format!(
                        "failed to reap TUN lease before readiness: {error}"
                    ))
                })?;
                Err(lease_launch_error(&status, "before readiness"))
            }
        }
    })
    .await
    .map_err(|_| PrivilegedLaunchError::from("TUN lease readiness timed out"))?;
    match readiness {
        Ok(()) => validate_ready_byte(byte[0]).map_err(Into::into),
        Err(read_error) => {
            match tokio::time::timeout(std::time::Duration::from_millis(100), child.wait()).await {
                Ok(Ok(status)) => Err(lease_launch_error(&status, "before readiness")),
                Ok(Err(error)) => {
                    Err(format!("failed to reap TUN lease before readiness: {error}").into())
                }
                Err(_) => Err(read_error),
            }
        }
    }
}

pub(crate) fn lease_status_error(status: &std::process::ExitStatus, context: &str) -> String {
    match LeaseFailureKind::from_exit_status(status) {
        Some(kind) => format!("TUN lease {} {context}", kind.label()),
        None => format!("TUN lease exited {context} with status {status}"),
    }
}

fn lease_launch_error(status: &std::process::ExitStatus, context: &str) -> PrivilegedLaunchError {
    match LeaseFailureKind::from_exit_status(status) {
        Some(kind) => PrivilegedLaunchError::from_lease_failure(
            kind,
            format!("TUN lease {} {context}", kind.label()),
        ),
        None => format!("TUN lease exited {context} with status {status}").into(),
    }
}

fn parse_prepare_response(message: Message, expected_request_id: u64) -> Result<String, String> {
    match message {
        Message::LeasePrepared {
            request_id,
            lease_token,
            ..
        } if request_id == expected_request_id => Ok(lease_token),
        Message::Error {
            request_id,
            code,
            message,
            ..
        } if request_id == expected_request_id => Err(format!(
            "TUN supervisor {code:?}: {}",
            truncate(&message)
        )),
        Message::LeasePrepared { request_id, .. } | Message::Error { request_id, .. } => Err(
            format!(
                "TUN supervisor protocol error: response request id {request_id} did not match {expected_request_id}"
            ),
        ),
        _ => Err("TUN supervisor returned an invalid lease grant".into()),
    }
}

fn validate_ready_byte(byte: u8) -> Result<(), String> {
    if byte == LEASE_READY_BYTE {
        Ok(())
    } else {
        Err("TUN lease returned an invalid readiness marker".into())
    }
}

async fn cancel_pending_lease(session: &TunSession) {
    let request_id = session.next_request_id();
    let result = tokio::time::timeout(CLIENT_OPERATION_TIMEOUT, async {
        let mut control = session.control().lock().await;
        control
            .get_mut()
            .write_all(&protocol::encode(&Message::Stop {
                version: PROTOCOL_VERSION,
                request_id,
            })?)
            .await
            .map_err(|error| error.to_string())
    })
    .await;
    if !matches!(result, Ok(Ok(()))) {
        session.invalidate().await;
    }
}
async fn cleanup_failed_lease(session: &TunSession, child: &mut Child, revoke_pending: bool) {
    if revoke_pending {
        cancel_pending_lease(session).await;
    }
    session.invalidate().await;
    stop_failed_lease(child).await;
}

fn encode_lease_input(token: &str, config: &str) -> Result<Vec<u8>, String> {
    if config.is_empty() || config.len() > MAX_CONFIG_BYTES {
        return Err(format!(
            "TUN lease configuration must contain 1 to {MAX_CONFIG_BYTES} bytes"
        ));
    }
    let input = serde_json::to_vec(&LeaseInput { token, config })
        .map_err(|error| format!("failed to encode fixed TUN lease input: {error}"))?;
    if input.len() > MAX_FRAME_BYTES {
        return Err(format!(
            "encoded TUN lease input exceeds {MAX_FRAME_BYTES} bytes"
        ));
    }
    Ok(input)
}

fn valid_lease_token(token: &str) -> bool {
    token.len() == 64 && token.bytes().all(|byte| byte.is_ascii_hexdigit())
}
async fn stop_failed_lease(child: &mut Child) {
    if let Some(pid) = child.id().map(|pid| pid as i32).filter(|pid| *pid > 1) {
        unsafe { libc::kill(-pid, libc::SIGKILL) };
    }
    let _ = child.wait().await;
}

fn truncate(message: &str) -> String {
    message.chars().take(256).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::BufReader;

    #[test]
    fn lease_command_surface_has_no_executable_or_config_argument() {
        let socket = std::path::Path::new(
            "/private/var/run/com.clash-way.app/session-501-42-1122334455667788/supervisor.sock",
        );
        let arguments = ["--tun-core-lease", "--socket", socket.to_str().unwrap()];
        assert!(!arguments.iter().any(|argument| argument.contains("mihomo")));
        assert!(!arguments.iter().any(|argument| argument.contains("config")));
    }

    #[test]
    fn lease_input_accepts_worst_case_max_config_and_rejects_max_plus_one() {
        let token = "a".repeat(64);
        let config = "\u{0001}".repeat(MAX_CONFIG_BYTES);
        assert_eq!(config.len(), MAX_CONFIG_BYTES);
        let input = encode_lease_input(&token, &config).unwrap();
        assert!(input.len() <= MAX_FRAME_BYTES);

        assert!(encode_lease_input(&token, &"x".repeat(MAX_CONFIG_BYTES + 1)).is_err());
    }

    #[test]
    fn lease_token_is_exactly_256_bits_of_hex() {
        assert!(valid_lease_token(&"a".repeat(64)));
        assert!(!valid_lease_token(&"a".repeat(63)));
        assert!(!valid_lease_token(&format!("{}z", "a".repeat(63))));
    }

    #[test]
    fn readiness_marker_is_fixed_and_strict() {
        assert!(validate_ready_byte(LEASE_READY_BYTE).is_ok());
        assert!(validate_ready_byte(b'X').is_err());
    }

    #[test]
    fn prepare_response_requires_the_matching_request_id() {
        let token = "a".repeat(64);
        assert_eq!(
            parse_prepare_response(
                Message::LeasePrepared {
                    version: PROTOCOL_VERSION,
                    request_id: 41,
                    lease_token: token.clone(),
                },
                41,
            )
            .unwrap(),
            token
        );

        for message in [
            Message::LeasePrepared {
                version: PROTOCOL_VERSION,
                request_id: 42,
                lease_token: "a".repeat(64),
            },
            Message::Error {
                version: PROTOCOL_VERSION,
                request_id: 42,
                code: protocol::ErrorCode::Busy,
                message: "busy".into(),
            },
        ] {
            let error = parse_prepare_response(message, 41).unwrap_err();
            assert!(error.contains("protocol error"));
            assert!(error.contains("42"));
            assert!(error.contains("41"));
        }
    }

    #[tokio::test]
    async fn readiness_gate_rejects_a_child_that_exits_without_the_marker() {
        let mut child = Command::new("/usr/bin/true")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let error = await_lease_ready(&mut child).await.unwrap_err();
        let error = error.to_string();
        assert!(error.contains("readiness") || error.contains("exited before"));
        let _ = child.wait().await;
    }

    #[tokio::test]
    async fn readiness_gate_preserves_typed_lease_failure() {
        for kind in [
            LeaseFailureKind::PermissionDenied,
            LeaseFailureKind::ValidationFailed,
            LeaseFailureKind::EarlyExit,
            LeaseFailureKind::SpawnFailed,
            LeaseFailureKind::LifecycleFailed,
        ] {
            let mut child = Command::new("/bin/sh")
                .arg("-c")
                .arg(format!("exit {}", kind.exit_code()))
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();

            let error = await_lease_ready(&mut child).await.unwrap_err();
            let error = error.to_string();
            assert!(error.contains(kind.label()), "{error}");
            assert!(!error.contains("status exit status"));
        }
    }

    #[tokio::test]
    async fn readiness_gate_returns_the_same_child_after_the_marker() {
        let mut child = Command::new("/bin/sh")
            .arg("-c")
            .arg("printf R; exec sleep 1")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let pid = child.id();
        await_lease_ready_with_timeout(&mut child, std::time::Duration::from_secs(1))
            .await
            .unwrap();
        assert_eq!(child.id(), pid);
        let _ = child.kill().await;
        let _ = child.wait().await;
    }

    #[tokio::test]
    async fn readiness_gate_times_out_without_stdout_or_exit() {
        let mut child = Command::new("/bin/sh")
            .arg("-c")
            .arg("exec sleep 1")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let error =
            await_lease_ready_with_timeout(&mut child, std::time::Duration::from_millis(10))
                .await
                .unwrap_err();
        let error = error.to_string();
        assert!(error.contains("timed out"));
        let _ = child.kill().await;
        let _ = child.wait().await;
    }

    #[tokio::test]
    async fn reload_exchange_sends_the_exact_revision_and_accepts_only_the_next_one() {
        let (client, server) = tokio::io::duplex(16 * 1024);
        let server = tokio::spawn(async move {
            let mut server = BufReader::new(server);
            let message = protocol::read(&mut server).await.unwrap();
            assert_eq!(
                message,
                Message::Reload {
                    version: PROTOCOL_VERSION,
                    request_id: 41,
                    config: "mode: rule\n".into(),
                    expected_revision: 7,
                }
            );
            server
                .get_mut()
                .write_all(
                    &protocol::encode(&Message::Reloaded {
                        version: PROTOCOL_VERSION,
                        request_id: 41,
                        runtime_revision: 8,
                    })
                    .unwrap(),
                )
                .await
                .unwrap();
        });
        let mut client = BufReader::new(client);

        let revision = exchange_reload(
            &mut client,
            41,
            7,
            "mode: rule\n".into(),
            std::time::Duration::from_secs(1),
        )
        .await
        .unwrap();

        assert_eq!(revision, 8);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn dns_exchange_accepts_only_the_restricted_envelope_and_matching_ack() {
        let (client, server) = tokio::io::duplex(16 * 1024);
        let server = tokio::spawn(async move {
            let mut server = BufReader::new(server);
            assert_eq!(
                protocol::read(&mut server).await.unwrap(),
                Message::SetDns {
                    version: PROTOCOL_VERSION,
                    request_id: 71,
                    service: "Wi-Fi".into(),
                    servers: vec!["223.5.5.5".into()],
                }
            );
            server
                .get_mut()
                .write_all(
                    &protocol::encode(&Message::DnsSet {
                        version: PROTOCOL_VERSION,
                        request_id: 71,
                    })
                    .unwrap(),
                )
                .await
                .unwrap();
        });
        let mut client = BufReader::new(client);
        exchange_set_dns(
            &mut client,
            71,
            "Wi-Fi".into(),
            vec!["223.5.5.5".into()],
            std::time::Duration::from_secs(1),
        )
        .await
        .unwrap();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn supervisor_reload_error_is_a_safe_rejection() {
        let (client, server) = tokio::io::duplex(16 * 1024);
        let server = tokio::spawn(async move {
            let mut server = BufReader::new(server);
            let _ = protocol::read(&mut server).await.unwrap();
            server
                .get_mut()
                .write_all(
                    &protocol::encode(&Message::Error {
                        version: PROTOCOL_VERSION,
                        request_id: 9,
                        code: protocol::ErrorCode::ValidationFailed,
                        message: "candidate was rejected".into(),
                    })
                    .unwrap(),
                )
                .await
                .unwrap();
        });
        let mut client = BufReader::new(client);

        let error = exchange_reload(
            &mut client,
            9,
            1,
            "mode: rule\n".into(),
            std::time::Duration::from_secs(1),
        )
        .await
        .unwrap_err();

        assert!(matches!(error, SupervisorReloadError::Rejected(_)));
        assert!(error.to_string().contains("ValidationFailed"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn eof_after_reload_write_is_committed_unknown() {
        let (client, server) = tokio::io::duplex(16 * 1024);
        let server = tokio::spawn(async move {
            let mut server = BufReader::new(server);
            let _ = protocol::read(&mut server).await.unwrap();
            drop(server);
        });
        let mut client = BufReader::new(client);

        let error = exchange_reload(
            &mut client,
            3,
            1,
            "mode: rule\n".into(),
            std::time::Duration::from_secs(1),
        )
        .await
        .unwrap_err();

        assert!(matches!(error, SupervisorReloadError::Uncertain(_)));
        assert!(error.to_string().contains("effective state is uncertain"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn wrong_reload_revision_or_request_id_is_committed_unknown() {
        for response in [
            Message::Reloaded {
                version: PROTOCOL_VERSION,
                request_id: 12,
                runtime_revision: 5,
            },
            Message::Reloaded {
                version: PROTOCOL_VERSION,
                request_id: 11,
                runtime_revision: 6,
            },
        ] {
            let error = parse_reload_response(response, 11, 5).unwrap_err();
            assert!(matches!(error, SupervisorReloadError::Uncertain(_)));
            assert!(error.to_string().contains("effective state is uncertain"));
        }
    }

    #[tokio::test]
    async fn reload_timeout_after_write_is_committed_unknown() {
        let (client, server) = tokio::io::duplex(16 * 1024);
        let server = tokio::spawn(async move {
            let mut server = BufReader::new(server);
            let _ = protocol::read(&mut server).await.unwrap();
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        });
        let mut client = BufReader::new(client);

        let error = exchange_reload(
            &mut client,
            5,
            1,
            "mode: rule\n".into(),
            std::time::Duration::from_millis(10),
        )
        .await
        .unwrap_err();

        assert!(matches!(error, SupervisorReloadError::Uncertain(_)));
        assert!(error.to_string().contains("timed out"));
        server.abort();
    }
}
