use super::{
    authorization::{MacPeerCredentialVerifier, PeerCredentialVerifier},
    lifecycle::LeaseArgs,
    protocol::{
        self, ConnectionRole, ErrorCode, HelloPhase, Message, MAX_CONFIG_BYTES, MAX_FRAME_BYTES,
        PROTOCOL_VERSION,
    },
};
use serde::Deserialize;
use std::{fmt, process::ExitStatus, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    net::UnixStream,
    signal::unix::{signal, SignalKind},
    time::timeout,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const START_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const MAX_LEASE_STDIN_BYTES: usize = MAX_FRAME_BYTES;
pub(crate) const LEASE_READY_BYTE: u8 = b'R';
const PERMISSION_DENIED_EXIT: i32 = 71;
const VALIDATION_FAILED_EXIT: i32 = 72;
const EARLY_EXIT: i32 = 73;
const SPAWN_FAILED_EXIT: i32 = 74;
const LIFECYCLE_FAILED_EXIT: i32 = 75;
const ENDPOINT_UNAVAILABLE_EXIT: i32 = 76;
const UNTRUSTED_LEASE_EXIT: i32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LeaseFailureKind {
    PermissionDenied,
    ValidationFailed,
    EarlyExit,
    SpawnFailed,
    LifecycleFailed,
    EndpointUnavailable,
}

impl LeaseFailureKind {
    fn from_error_code(code: ErrorCode) -> Self {
        match code {
            ErrorCode::PermissionDenied => Self::PermissionDenied,
            ErrorCode::ValidationFailed => Self::ValidationFailed,
            ErrorCode::EarlyExit => Self::EarlyExit,
            ErrorCode::SpawnFailed => Self::SpawnFailed,
            ErrorCode::EndpointUnavailable => Self::EndpointUnavailable,
            _ => Self::LifecycleFailed,
        }
    }

    pub(crate) fn from_exit_status(status: &ExitStatus) -> Option<Self> {
        match status.code()? {
            PERMISSION_DENIED_EXIT => Some(Self::PermissionDenied),
            VALIDATION_FAILED_EXIT => Some(Self::ValidationFailed),
            EARLY_EXIT => Some(Self::EarlyExit),
            SPAWN_FAILED_EXIT => Some(Self::SpawnFailed),
            LIFECYCLE_FAILED_EXIT => Some(Self::LifecycleFailed),
            ENDPOINT_UNAVAILABLE_EXIT => Some(Self::EndpointUnavailable),
            _ => None,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::PermissionDenied => "PermissionDenied",
            Self::ValidationFailed => "ValidationFailed",
            Self::EarlyExit => "EarlyExit",
            Self::SpawnFailed => "SpawnFailed",
            Self::LifecycleFailed => "LifecycleFailed",
            Self::EndpointUnavailable => "EndpointUnavailable",
        }
    }

    pub(crate) fn exit_code(self) -> i32 {
        match self {
            Self::PermissionDenied => PERMISSION_DENIED_EXIT,
            Self::ValidationFailed => VALIDATION_FAILED_EXIT,
            Self::EarlyExit => EARLY_EXIT,
            Self::SpawnFailed => SPAWN_FAILED_EXIT,
            Self::LifecycleFailed => LIFECYCLE_FAILED_EXIT,
            Self::EndpointUnavailable => ENDPOINT_UNAVAILABLE_EXIT,
        }
    }
}

#[derive(Debug)]
pub(crate) struct LeaseRunError {
    kind: LeaseFailureKind,
    message: String,
    trusted_exit: bool,
}

impl LeaseRunError {
    fn new(kind: LeaseFailureKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            trusted_exit: true,
        }
    }

    fn untrusted(kind: LeaseFailureKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            trusted_exit: false,
        }
    }

    pub(crate) fn exit_code(&self) -> i32 {
        if self.trusted_exit {
            self.kind.exit_code()
        } else {
            UNTRUSTED_LEASE_EXIT
        }
    }
}

impl fmt::Display for LeaseRunError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.kind.label(), self.message)
    }
}

impl From<String> for LeaseRunError {
    fn from(message: String) -> Self {
        Self::untrusted(LeaseFailureKind::LifecycleFailed, message)
    }
}

impl From<&str> for LeaseRunError {
    fn from(message: &str) -> Self {
        Self::untrusted(LeaseFailureKind::LifecycleFailed, message)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LeaseInput {
    token: String,
    config: String,
}

pub(crate) async fn run(args: LeaseArgs) -> Result<(), LeaseRunError> {
    if unsafe { libc::geteuid() } == 0 {
        return Err(LeaseRunError::untrusted(
            LeaseFailureKind::PermissionDenied,
            "TUN lease refuses effective uid 0",
        ));
    }
    let input = read_input().await?;
    let stream = timeout(CONNECT_TIMEOUT, UnixStream::connect(&args.socket_path))
        .await
        .map_err(|_| "TUN lease connection timed out".to_string())?
        .map_err(|error| format!("failed to connect TUN lease: {error}"))?;
    let peer = MacPeerCredentialVerifier.verify(&stream)?;
    if peer.uid != 0 {
        return Err(LeaseRunError::untrusted(
            LeaseFailureKind::PermissionDenied,
            "TUN lease refused a non-root supervisor peer",
        ));
    }
    let pid = std::process::id();
    let uid = unsafe { libc::geteuid() };
    let mut stream = BufReader::new(stream);
    write_message(
        stream.get_mut(),
        &Message::Hello {
            version: PROTOCOL_VERSION,
            request_id: 1,
            phase: HelloPhase::Authenticate,
            role: ConnectionRole::Lease,
            nonce: None,
            lease_token: Some(input.token),
            client_pid: pid,
            app_uid: uid,
            supervisor_pid: None,
        },
    )
    .await?;
    match timeout(CONNECT_TIMEOUT, protocol::read_handshake(&mut stream))
        .await
        .map_err(|_| "TUN lease handshake timed out".to_string())??
    {
        Message::Hello {
            request_id: 1,
            phase: HelloPhase::Ready,
            role: ConnectionRole::Lease,
            supervisor_pid: Some(supervisor_pid),
            app_uid,
            ..
        } if supervisor_pid == peer.pid && app_uid == uid => {}
        Message::Error {
            request_id,
            code,
            message,
            ..
        } => {
            return Err(classified_error_for_request(
                request_id, 1, code, &message, false,
            ))
        }
        _ => return Err("TUN supervisor returned an invalid lease handshake".into()),
    }
    write_message(
        stream.get_mut(),
        &Message::Start {
            version: PROTOCOL_VERSION,
            request_id: 2,
            config: input.config,
        },
    )
    .await?;
    let started = timeout(START_TIMEOUT, protocol::read(&mut stream))
        .await
        .map_err(|_| "privileged Mihomo start timed out".to_string())??;
    let start_request_id = match started {
        Message::Started { request_id: 2, .. } => 2,
        Message::Error {
            request_id,
            code,
            message,
            ..
        } => {
            return Err(classified_error_for_request(
                request_id, 2, code, &message, true,
            ))
        }
        _ => return Err("TUN supervisor returned an invalid start response".into()),
    };
    signal_ready().await?;

    let mut terminate = signal(SignalKind::terminate()).map_err(|error| error.to_string())?;
    let mut interrupt = signal(SignalKind::interrupt()).map_err(|error| error.to_string())?;
    loop {
        tokio::select! {
            message = protocol::read(&mut stream) => match message {
                Ok(Message::Exited { start_request_id: id, cause_request_id, code, signal, .. }) if id == start_request_id => {
                    return classify_exit(code, signal, cause_request_id, None);
                }
                Ok(Message::Error { request_id, code, message, .. }) => {
                    return Err(classified_error_for_request(
                        request_id,
                        start_request_id,
                        code,
                        &message,
                        true,
                    ))
                },
                Ok(_) => return Err("TUN lease received an unexpected supervisor message".into()),
                Err(_) => return Err("TUN supervisor disconnected before root Mihomo was reaped".into()),
            },
            _ = terminate.recv() => {
                return request_stop_and_wait(&mut stream, start_request_id).await;
            }
            _ = interrupt.recv() => {
                return request_stop_and_wait(&mut stream, start_request_id).await;
            }
        }
    }
}

async fn signal_ready() -> Result<(), String> {
    write_ready(&mut tokio::io::stdout()).await
}

async fn write_ready<W: AsyncWrite + Unpin>(writer: &mut W) -> Result<(), String> {
    writer
        .write_all(&[LEASE_READY_BYTE])
        .await
        .map_err(|error| format!("failed to write fixed TUN lease readiness: {error}"))?;
    writer
        .flush()
        .await
        .map_err(|error| format!("failed to flush fixed TUN lease readiness: {error}"))
}

async fn read_input() -> Result<LeaseInput, String> {
    let mut bytes = Vec::new();
    tokio::io::stdin()
        .take((MAX_LEASE_STDIN_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .await
        .map_err(|error| format!("failed to read TUN lease input: {error}"))?;
    if bytes.len() > MAX_LEASE_STDIN_BYTES {
        return Err("TUN lease input exceeds the fixed bound".into());
    }
    parse_input(&bytes)
}

fn parse_input(bytes: &[u8]) -> Result<LeaseInput, String> {
    if bytes.len() > MAX_LEASE_STDIN_BYTES {
        return Err("TUN lease input exceeds the fixed bound".into());
    }
    let input: LeaseInput =
        serde_json::from_slice(bytes).map_err(|_| "TUN lease input is malformed".to_string())?;
    if input.token.len() != 64
        || !input.token.bytes().all(|byte| byte.is_ascii_hexdigit())
        || input.config.is_empty()
        || input.config.len() > MAX_CONFIG_BYTES
    {
        return Err("TUN lease input failed validation".into());
    }
    Ok(input)
}

async fn request_stop_and_wait(
    stream: &mut BufReader<UnixStream>,
    start_request_id: u64,
) -> Result<(), LeaseRunError> {
    write_message(
        stream.get_mut(),
        &Message::Stop {
            version: PROTOCOL_VERSION,
            request_id: 3,
        },
    )
    .await?;
    loop {
        match protocol::read(stream).await {
            Ok(Message::Exited {
                start_request_id: id,
                cause_request_id,
                code,
                signal,
                ..
            }) if id == start_request_id => {
                return classify_exit(code, signal, cause_request_id, Some(3));
            }
            Ok(Message::Error {
                request_id,
                code,
                message,
                ..
            }) => {
                return Err(classified_error_for_request(
                    request_id, 3, code, &message, true,
                ))
            }
            Ok(_) => {}
            Err(_) => return Err("TUN supervisor disconnected before confirming root reap".into()),
        }
    }
}

async fn write_message(stream: &mut UnixStream, message: &Message) -> Result<(), String> {
    stream
        .write_all(&protocol::encode(message)?)
        .await
        .map_err(|error| format!("failed to write TUN lease frame: {error}"))
}
fn classify_exit(
    code: Option<i32>,
    signal: Option<i32>,
    cause_request_id: Option<u64>,
    expected_stop_request_id: Option<u64>,
) -> Result<(), LeaseRunError> {
    if expected_stop_request_id.is_none() {
        return Err(LeaseRunError::new(
            LeaseFailureKind::EarlyExit,
            "privileged Mihomo exited without an acknowledged stop request",
        ));
    }
    if cause_request_id != expected_stop_request_id {
        return Err(LeaseRunError::new(
            LeaseFailureKind::LifecycleFailed,
            "privileged Mihomo exit did not acknowledge the stop request",
        ));
    }
    match (code, signal) {
        (Some(0), None) | (None, Some(libc::SIGTERM)) | (None, Some(libc::SIGKILL)) => Ok(()),
        (Some(code), None) => Err(LeaseRunError::new(
            LeaseFailureKind::LifecycleFailed,
            format!("privileged Mihomo exited with code {code}"),
        )),
        (None, Some(signal)) => Err(LeaseRunError::new(
            LeaseFailureKind::LifecycleFailed,
            format!("privileged Mihomo exited after signal {signal}"),
        )),
        _ => Err(LeaseRunError::new(
            LeaseFailureKind::LifecycleFailed,
            "privileged Mihomo returned an invalid exit status",
        )),
    }
}
fn classified_error(code: ErrorCode, message: &str) -> LeaseRunError {
    let message = message.chars().take(256).collect::<String>();
    LeaseRunError::new(LeaseFailureKind::from_error_code(code), message)
}

fn classified_error_for_request(
    request_id: u64,
    expected_request_id: u64,
    code: ErrorCode,
    message: &str,
    trusted_exit: bool,
) -> LeaseRunError {
    if request_id != expected_request_id {
        return LeaseRunError::untrusted(
            LeaseFailureKind::LifecycleFailed,
            format!(
                "TUN supervisor protocol error: response request id {request_id} did not match {expected_request_id}"
            ),
        );
    }
    let mut error = classified_error(code, message);
    error.trusted_exit = trusted_exit;
    error
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_stop_accepts_term_or_kill_only_for_the_matching_request() {
        assert!(classify_exit(Some(0), None, Some(3), Some(3)).is_ok());
        assert!(classify_exit(None, Some(libc::SIGTERM), Some(3), Some(3)).is_ok());
        assert!(classify_exit(None, Some(libc::SIGKILL), Some(3), Some(3)).is_ok());

        assert!(classify_exit(None, Some(libc::SIGKILL), None, None).is_err());
        assert!(classify_exit(None, Some(libc::SIGKILL), Some(4), Some(3)).is_err());
        assert!(classify_exit(Some(7), None, Some(3), Some(3))
            .unwrap_err()
            .to_string()
            .contains("code 7"));
    }

    #[test]
    fn supervisor_error_codes_have_stable_lease_exit_codes() {
        let cases = [
            (
                ErrorCode::PermissionDenied,
                LeaseFailureKind::PermissionDenied,
            ),
            (
                ErrorCode::ValidationFailed,
                LeaseFailureKind::ValidationFailed,
            ),
            (ErrorCode::EarlyExit, LeaseFailureKind::EarlyExit),
            (ErrorCode::SpawnFailed, LeaseFailureKind::SpawnFailed),
            (
                ErrorCode::EndpointUnavailable,
                LeaseFailureKind::EndpointUnavailable,
            ),
            (
                ErrorCode::LifecycleFailed,
                LeaseFailureKind::LifecycleFailed,
            ),
        ];
        for (code, expected) in cases {
            let error = classified_error(code, "sanitized");
            assert_eq!(error.kind, expected);
            assert_eq!(error.exit_code(), expected.exit_code());
        }
    }

    #[test]
    fn supervisor_errors_must_match_each_lease_phase_request() {
        for expected_request_id in [1, 2, 3] {
            let matching = classified_error_for_request(
                expected_request_id,
                expected_request_id,
                ErrorCode::EndpointUnavailable,
                "endpoint unavailable",
                expected_request_id != 1,
            );
            assert_eq!(matching.kind, LeaseFailureKind::EndpointUnavailable);

            let mismatched = classified_error_for_request(
                expected_request_id + 100,
                expected_request_id,
                ErrorCode::EndpointUnavailable,
                "endpoint unavailable",
                true,
            );
            assert_eq!(mismatched.kind, LeaseFailureKind::LifecycleFailed);
            assert_eq!(mismatched.exit_code(), UNTRUSTED_LEASE_EXIT);
            assert!(mismatched.to_string().contains("protocol error"));
        }
    }

    #[test]
    fn only_matched_supervisor_errors_after_token_consumption_are_typed_exits() {
        let handshake =
            classified_error_for_request(1, 1, ErrorCode::PermissionDenied, "rejected", false);
        let start =
            classified_error_for_request(2, 2, ErrorCode::EndpointUnavailable, "retry", true);
        let local = LeaseRunError::from("local transport failure");

        assert_eq!(handshake.exit_code(), UNTRUSTED_LEASE_EXIT);
        assert_eq!(local.exit_code(), UNTRUSTED_LEASE_EXIT);
        assert_eq!(
            start.exit_code(),
            LeaseFailureKind::EndpointUnavailable.exit_code()
        );
    }

    #[test]
    fn stdin_bound_accepts_worst_case_max_config_and_rejects_max_plus_one() {
        let token = "a".repeat(64);
        let config = "\u{0001}".repeat(MAX_CONFIG_BYTES);
        let input = serde_json::to_vec(&serde_json::json!({
            "token": token,
            "config": config,
        }))
        .unwrap();
        assert!(input.len() <= MAX_LEASE_STDIN_BYTES);
        assert_eq!(parse_input(&input).unwrap().config.len(), MAX_CONFIG_BYTES);

        let oversized = serde_json::to_vec(&serde_json::json!({
            "token": "a".repeat(64),
            "config": "x".repeat(MAX_CONFIG_BYTES + 1),
        }))
        .unwrap();
        assert!(parse_input(&oversized).is_err());
    }

    #[tokio::test]
    async fn readiness_writer_flushes_exactly_one_fixed_byte() {
        let (mut writer, mut reader) = tokio::io::duplex(8);
        write_ready(&mut writer).await.unwrap();

        let mut marker = [0_u8; 1];
        reader.read_exact(&mut marker).await.unwrap();
        assert_eq!(marker, [LEASE_READY_BYTE]);
        assert!(timeout(Duration::from_millis(10), reader.read_u8())
            .await
            .is_err());
    }
}
