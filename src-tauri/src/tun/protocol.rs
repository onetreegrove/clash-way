use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufRead, AsyncBufReadExt};

pub(crate) const PROTOCOL_VERSION: u16 = 1;
pub(crate) const MAX_CONFIG_BYTES: usize = 8 * 1024 * 1024;
// One raw byte can expand to six ASCII bytes as a JSON `\u00xx` escape.
// Keep envelope headroom separate so every accepted raw config is encodable.
const JSON_WORST_CASE_EXPANSION: usize = 6;
const MAX_FRAME_ENVELOPE_BYTES: usize = 64 * 1024;
pub(crate) const MAX_FRAME_BYTES: usize =
    MAX_CONFIG_BYTES * JSON_WORST_CASE_EXPANSION + MAX_FRAME_ENVELOPE_BYTES;
pub(crate) const MAX_HANDSHAKE_FRAME_BYTES: usize = 8 * 1024;
const MAX_PROOF_BYTES: usize = 256;
const MAX_ERROR_MESSAGE_BYTES: usize = 4096;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Message {
    Hello {
        version: u16,
        request_id: u64,
        phase: HelloPhase,
        role: ConnectionRole,
        nonce: Option<String>,
        lease_token: Option<String>,
        client_pid: u32,
        app_uid: u32,
        supervisor_pid: Option<u32>,
    },
    Start {
        version: u16,
        request_id: u64,
        config: String,
    },
    Started {
        version: u16,
        request_id: u64,
        core_pid: u32,
        runtime_revision: u64,
    },
    Reload {
        version: u16,
        request_id: u64,
        config: String,
        expected_revision: u64,
    },
    Reloaded {
        version: u16,
        request_id: u64,
        runtime_revision: u64,
    },
    PrepareLease {
        version: u16,
        request_id: u64,
        lease_pid: u32,
    },
    LeasePrepared {
        version: u16,
        request_id: u64,
        lease_token: String,
    },
    SetDns {
        version: u16,
        request_id: u64,
        service: String,
        servers: Vec<String>,
    },
    DnsSet {
        version: u16,
        request_id: u64,
    },
    Exited {
        version: u16,
        start_request_id: u64,
        cause_request_id: Option<u64>,
        code: Option<i32>,
        signal: Option<i32>,
    },
    Stop {
        version: u16,
        request_id: u64,
    },
    Shutdown {
        version: u16,
        request_id: u64,
    },
    Error {
        version: u16,
        request_id: u64,
        code: ErrorCode,
        message: String,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum HelloPhase {
    Authenticate,
    Ready,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ConnectionRole {
    Control,
    Lease,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ErrorCode {
    InvalidVersion,
    Unauthorized,
    InvalidRequest,
    Busy,
    RevisionConflict,
    EndpointUnavailable,
    SpawnFailed,
    PermissionDenied,
    ValidationFailed,
    EarlyExit,
    LifecycleFailed,
    Internal,
}

impl Message {
    fn version(&self) -> u16 {
        match self {
            Self::Hello { version, .. }
            | Self::Start { version, .. }
            | Self::Started { version, .. }
            | Self::Reload { version, .. }
            | Self::Reloaded { version, .. }
            | Self::PrepareLease { version, .. }
            | Self::LeasePrepared { version, .. }
            | Self::SetDns { version, .. }
            | Self::DnsSet { version, .. }
            | Self::Exited { version, .. }
            | Self::Stop { version, .. }
            | Self::Shutdown { version, .. }
            | Self::Error { version, .. } => *version,
        }
    }

    fn validate(&self) -> Result<(), String> {
        if self.version() != PROTOCOL_VERSION {
            return Err(format!(
                "unsupported TUN supervisor protocol version {}",
                self.version()
            ));
        }
        match self {
            Self::Hello {
                request_id,
                phase: HelloPhase::Authenticate,
                role: ConnectionRole::Control,
                nonce: Some(nonce),
                lease_token: None,
                supervisor_pid: None,
                client_pid,
                ..
            } if valid_request_id(*request_id) && valid_proof(nonce) && *client_pid != 0 => Ok(()),
            Self::Hello {
                request_id,
                phase: HelloPhase::Authenticate,
                role: ConnectionRole::Lease,
                nonce: None,
                lease_token: Some(lease_token),
                supervisor_pid: None,
                client_pid,
                ..
            } if valid_request_id(*request_id) && valid_proof(lease_token) && *client_pid != 0 => {
                Ok(())
            }
            Self::Hello {
                request_id,
                phase: HelloPhase::Ready,
                nonce: None,
                lease_token: None,
                supervisor_pid: Some(supervisor_pid),
                client_pid,
                ..
            } if valid_request_id(*request_id) && *supervisor_pid != 0 && *client_pid != 0 => {
                Ok(())
            }
            Self::Hello { .. } => Err("invalid TUN supervisor hello envelope".into()),
            Self::Start {
                request_id, config, ..
            } if valid_request_id(*request_id) && valid_config(config) => {
                Ok(())
            }
            Self::Start { .. } => Err(format!(
                "TUN supervisor configuration must contain 1 to {MAX_CONFIG_BYTES} bytes"
            )),
            Self::Started {
                request_id,
                core_pid,
                runtime_revision,
                ..
            } if valid_request_id(*request_id) && *core_pid != 0 && *runtime_revision != 0 => Ok(()),
            Self::Started { .. } => Err("invalid TUN supervisor started envelope".into()),
            Self::Reload {
                request_id,
                config,
                expected_revision,
                ..
            } if valid_request_id(*request_id)
                && valid_config(config)
                && *expected_revision != 0 => Ok(()),
            Self::Reload { .. } => Err(format!(
                "TUN supervisor reload requires a non-zero revision and 1 to {MAX_CONFIG_BYTES} config bytes"
            )),
            Self::Reloaded {
                request_id,
                runtime_revision,
                ..
            } if valid_request_id(*request_id) && *runtime_revision != 0 => Ok(()),
            Self::Reloaded { .. } => {
                Err("invalid TUN supervisor reloaded envelope".into())
            }
            Self::PrepareLease {
                request_id,
                lease_pid,
                ..
            } if *request_id != 0 && *lease_pid != 0 => Ok(()),
            Self::PrepareLease { .. } => {
                Err("invalid TUN supervisor prepare_lease envelope".into())
            }
            Self::LeasePrepared {
                request_id,
                lease_token,
                ..
            } if *request_id != 0 && valid_proof(lease_token) => Ok(()),
            Self::LeasePrepared { .. } => {
                Err("invalid TUN supervisor lease_prepared envelope".into())
            }
            Self::SetDns {
                request_id,
                service,
                servers,
                ..
            } if valid_request_id(*request_id)
                && valid_service(service)
                && valid_dns_servers(servers) =>
            {
                Ok(())
            }
            Self::SetDns { .. } => Err("invalid restricted DNS request".into()),
            Self::DnsSet { request_id, .. } if valid_request_id(*request_id) => Ok(()),
            Self::DnsSet { .. } => Err("invalid DNS acknowledgement request id".into()),
            Self::Exited {
                start_request_id,
                cause_request_id,
                code,
                signal,
                ..
            } if *start_request_id != 0
                && cause_request_id.is_none_or(|request_id| request_id != 0)
                && (code.is_some() != signal.is_some()) =>
            {
                Ok(())
            }
            Self::Exited { .. } => Err("invalid TUN supervisor exited envelope".into()),
            Self::Error {
                request_id,
                message,
                ..
            } if *request_id != 0 && message.len() <= MAX_ERROR_MESSAGE_BYTES => Ok(()),
            Self::Error { .. } => Err("TUN supervisor error message is too long".into()),
            Self::Stop { request_id, .. } | Self::Shutdown { request_id, .. }
                if *request_id != 0 =>
            {
                Ok(())
            }
            Self::Stop { .. } | Self::Shutdown { .. } => {
                Err("TUN supervisor request id must be non-zero".into())
            }
        }
    }
}

fn valid_request_id(request_id: u64) -> bool {
    request_id != 0
}

fn valid_proof(proof: &str) -> bool {
    !proof.is_empty() && proof.len() <= MAX_PROOF_BYTES
}

fn valid_config(config: &str) -> bool {
    !config.is_empty() && config.len() <= MAX_CONFIG_BYTES
}

fn valid_service(service: &str) -> bool {
    !service.is_empty()
        && service.len() <= 128
        && !service.starts_with('*')
        && !service.contains(['\0', '\n', '\r'])
}

fn valid_dns_servers(servers: &[String]) -> bool {
    servers.len() <= 16
        && servers
            .iter()
            .all(|server| server.parse::<std::net::IpAddr>().is_ok())
}

pub(crate) fn encode(message: &Message) -> Result<Vec<u8>, String> {
    message.validate()?;
    let mut frame = serde_json::to_vec(message)
        .map_err(|error| format!("failed to encode TUN supervisor message: {error}"))?;
    frame.push(b'\n');
    if frame.len() > MAX_FRAME_BYTES {
        return Err(format!(
            "TUN supervisor frame exceeds {MAX_FRAME_BYTES} bytes"
        ));
    }
    Ok(frame)
}

pub(crate) fn decode(frame: &[u8]) -> Result<Message, String> {
    if frame.is_empty() || frame.len() > MAX_FRAME_BYTES {
        return Err(format!(
            "TUN supervisor frame must contain 1 to {MAX_FRAME_BYTES} bytes"
        ));
    }
    if frame.last() != Some(&b'\n') {
        return Err("TUN supervisor frame is not newline terminated".into());
    }
    if frame[..frame.len() - 1].contains(&b'\n') {
        return Err("TUN supervisor frame contains more than one JSON line".into());
    }
    let message: Message = serde_json::from_slice(&frame[..frame.len() - 1])
        .map_err(|error| format!("invalid TUN supervisor frame: {error}"))?;
    message.validate()?;
    Ok(message)
}

pub(crate) async fn read<R>(reader: &mut R) -> Result<Message, String>
where
    R: AsyncBufRead + Unpin,
{
    read_with_limit(reader, MAX_FRAME_BYTES).await
}

pub(crate) async fn read_handshake<R>(reader: &mut R) -> Result<Message, String>
where
    R: AsyncBufRead + Unpin,
{
    read_with_limit(reader, MAX_HANDSHAKE_FRAME_BYTES).await
}

pub(crate) async fn read_with_limit<R>(reader: &mut R, limit: usize) -> Result<Message, String>
where
    R: AsyncBufRead + Unpin,
{
    if limit == 0 || limit > MAX_FRAME_BYTES {
        return Err("invalid TUN supervisor frame limit".into());
    }
    let mut frame = Vec::new();
    loop {
        let available = reader
            .fill_buf()
            .await
            .map_err(|error| format!("failed to read TUN supervisor frame: {error}"))?;
        if available.is_empty() {
            return Err("TUN supervisor closed before sending a complete frame".into());
        }
        let take = available
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(available.len(), |position| position + 1);
        if frame.len().saturating_add(take) > limit {
            return Err(format!("TUN supervisor frame exceeds {limit} bytes"));
        }
        let terminated = available[take - 1] == b'\n';
        frame.extend_from_slice(&available[..take]);
        reader.consume(take);
        if terminated {
            return decode(&frame);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncWriteExt, BufReader},
        time::{timeout, Duration},
    };

    fn stop() -> Message {
        Message::Stop {
            version: PROTOCOL_VERSION,
            request_id: 50,
        }
    }

    #[test]
    fn round_trips_strict_json_lines() {
        let messages = [
            Message::Hello {
                version: PROTOCOL_VERSION,
                request_id: 1,
                phase: HelloPhase::Authenticate,
                role: ConnectionRole::Control,
                nonce: Some("secret".into()),
                lease_token: None,
                client_pid: 10,
                app_uid: 501,
                supervisor_pid: None,
            },
            Message::Start {
                version: PROTOCOL_VERSION,
                request_id: 2,
                config: "tun:\n  enable: true".into(),
            },
            Message::Started {
                version: PROTOCOL_VERSION,
                request_id: 2,
                core_pid: 20,
                runtime_revision: 1,
            },
            Message::Reload {
                version: PROTOCOL_VERSION,
                request_id: 21,
                config: "tun:\n  enable: true".into(),
                expected_revision: 1,
            },
            Message::Reloaded {
                version: PROTOCOL_VERSION,
                request_id: 21,
                runtime_revision: 2,
            },
            Message::PrepareLease {
                version: PROTOCOL_VERSION,
                request_id: 3,
                lease_pid: 30,
            },
            Message::LeasePrepared {
                version: PROTOCOL_VERSION,
                request_id: 3,
                lease_token: "single-use-token".into(),
            },
            Message::SetDns {
                version: PROTOCOL_VERSION,
                request_id: 31,
                service: "Wi-Fi".into(),
                servers: vec!["223.5.5.5".into()],
            },
            Message::DnsSet {
                version: PROTOCOL_VERSION,
                request_id: 31,
            },
            Message::Hello {
                version: PROTOCOL_VERSION,
                request_id: 4,
                phase: HelloPhase::Authenticate,
                role: ConnectionRole::Lease,
                nonce: None,
                lease_token: Some("single-use-token".into()),
                client_pid: 30,
                app_uid: 501,
                supervisor_pid: None,
            },
            Message::Exited {
                version: PROTOCOL_VERSION,
                start_request_id: 2,
                cause_request_id: None,
                code: Some(0),
                signal: None,
            },
            stop(),
            Message::Shutdown {
                version: PROTOCOL_VERSION,
                request_id: 60,
            },
            Message::Error {
                version: PROTOCOL_VERSION,
                request_id: 3,
                code: ErrorCode::Busy,
                message: "busy".into(),
            },
        ];
        for message in messages {
            assert_eq!(decode(&encode(&message).unwrap()).unwrap(), message);
        }
    }

    #[test]
    fn rejects_unknown_fields_operations_and_versions() {
        assert!(
            decode(b"{\"op\":\"stop\",\"version\":1,\"request_id\":1,\"extra\":true}\n").is_err()
        );
        assert!(decode(b"{\"op\":\"execute\",\"version\":1,\"request_id\":1}\n").is_err());
        assert!(decode(b"{\"op\":\"stop\",\"version\":2,\"request_id\":1}\n").is_err());
        assert!(decode(b"{\"op\":\"stop\",\"version\":1,\"request_id\":1}").is_err());
        assert!(encode(&Message::SetDns {
            version: PROTOCOL_VERSION,
            request_id: 1,
            service: "Wi-Fi\n--setwebproxy".into(),
            servers: vec!["223.5.5.5".into()],
        })
        .is_err());
        assert!(encode(&Message::SetDns {
            version: PROTOCOL_VERSION,
            request_id: 1,
            service: "Wi-Fi".into(),
            servers: vec!["dns.example".into()],
        })
        .is_err());
    }

    #[test]
    fn revision_conflict_errors_round_trip_and_remain_strict() {
        let error = Message::Error {
            version: PROTOCOL_VERSION,
            request_id: 21,
            code: ErrorCode::RevisionConflict,
            message: "runtime revision changed".into(),
        };
        assert_eq!(decode(&encode(&error).unwrap()).unwrap(), error);
        assert!(decode(
            b"{\"op\":\"error\",\"version\":1,\"request_id\":21,\"code\":\"future_conflict\",\"message\":\"conflict\"}\n"
        )
        .is_err());
        assert!(decode(
            b"{\"op\":\"error\",\"version\":1,\"request_id\":21,\"code\":\"revision_conflict\",\"message\":\"conflict\",\"extra\":true}\n"
        )
        .is_err());
    }

    #[test]
    fn rejects_path_shaped_start_requests_and_oversized_config_content() {
        assert!(decode(
            b"{\"op\":\"start\",\"version\":1,\"request_id\":1,\"runtime_config\":\"/tmp/a\"}\n"
        )
        .is_err());
        let oversized = Message::Start {
            version: PROTOCOL_VERSION,
            request_id: 1,
            config: "x".repeat(MAX_CONFIG_BYTES + 1),
        };
        assert!(encode(&oversized)
            .unwrap_err()
            .contains("configuration must contain"));
    }

    #[test]
    fn raw_config_limit_is_encodable_after_worst_case_json_escaping() {
        {
            let control_heavy = "\u{0001}".repeat(MAX_CONFIG_BYTES);
            assert_eq!(control_heavy.len(), MAX_CONFIG_BYTES);
            let frame = encode(&Message::Start {
                version: PROTOCOL_VERSION,
                request_id: 1,
                config: control_heavy,
            })
            .unwrap();
            assert!(frame.len() <= MAX_FRAME_BYTES);
        }

        {
            let pattern = "\n\"\u{0002}";
            let repeats = MAX_CONFIG_BYTES / pattern.len();
            let mut mixed = pattern.repeat(repeats);
            mixed.push_str(&"x".repeat(MAX_CONFIG_BYTES - mixed.len()));
            assert_eq!(mixed.len(), MAX_CONFIG_BYTES);
            assert!(mixed.contains('\n'));
            assert!(mixed.contains('"'));
            assert!(mixed.contains('\u{0002}'));
            let frame = encode(&Message::Start {
                version: PROTOCOL_VERSION,
                request_id: 2,
                config: mixed,
            })
            .unwrap();
            assert!(frame.len() <= MAX_FRAME_BYTES);
        }
    }

    #[test]
    fn responses_require_correlation_ids_and_started_cannot_carry_a_lease_token() {
        assert!(decode(
            b"{\"op\":\"started\",\"version\":1,\"request_id\":2,\"core_pid\":3,\"runtime_revision\":1,\"lease_token\":\"old\"}\n"
        )
        .is_err());
        assert!(encode(&Message::PrepareLease {
            version: PROTOCOL_VERSION,
            request_id: 0,
            lease_pid: 99,
        })
        .is_err());
        assert!(encode(&Message::Exited {
            version: PROTOCOL_VERSION,
            start_request_id: 0,
            cause_request_id: None,
            code: Some(1),
            signal: None,
        })
        .is_err());
        assert!(encode(&Message::Error {
            version: PROTOCOL_VERSION,
            request_id: 0,
            code: ErrorCode::InvalidRequest,
            message: "invalid".into(),
        })
        .is_err());
    }

    #[tokio::test]
    async fn pre_auth_reader_rejects_oversized_and_slow_frames_at_the_small_limit() {
        let oversized = vec![b'x'; MAX_HANDSHAKE_FRAME_BYTES + 1];
        let mut reader = BufReader::new(oversized.as_slice());
        assert!(read_handshake(&mut reader)
            .await
            .unwrap_err()
            .contains(&MAX_HANDSHAKE_FRAME_BYTES.to_string()));

        let (reader_side, mut writer_side) = tokio::io::duplex(512);
        let writer = tokio::spawn(async move {
            let chunk = [b'x'; 128];
            for _ in 0..=(MAX_HANDSHAKE_FRAME_BYTES / chunk.len()) {
                if writer_side.write_all(&chunk).await.is_err() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        });
        let mut reader = BufReader::new(reader_side);
        let error = timeout(Duration::from_secs(1), read_handshake(&mut reader))
            .await
            .expect("slow handshake reader must enforce its byte limit")
            .unwrap_err();
        assert!(error.contains(&MAX_HANDSHAKE_FRAME_BYTES.to_string()));
        drop(reader);
        writer.await.unwrap();
    }

    #[tokio::test]
    async fn bounded_reader_fails_before_unbounded_growth() {
        let input = vec![b'x'; MAX_FRAME_BYTES + 1];
        let mut reader = BufReader::new(input.as_slice());
        assert!(read(&mut reader).await.unwrap_err().contains("exceeds"));
    }
}
