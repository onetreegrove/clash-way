use super::authorization::{hash_proof, proof_matches_hash, PeerCredentials, SupervisorLaunch};
use std::{
    ffi::{CString, OsString},
    fs,
    os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub(crate) const ROOT_RUN_BASE: &str = "/private/var/run/com.clash-way.app";
const SOCKET_NAME: &str = "supervisor.sock";
const LEASE_TOKEN_TTL: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SupervisorArgs {
    pub(crate) socket_path: PathBuf,
    pub(crate) nonce_hash: String,
    pub(crate) app_pid: u32,
    pub(crate) app_uid: u32,
    pub(crate) mihomo_executable: PathBuf,
    pub(crate) source_data_dir: PathBuf,
    pub(crate) privileged_data_dir: PathBuf,
    pub(crate) privileged_runtime_dir: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LeaseArgs {
    pub(crate) socket_path: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum InternalMode {
    Supervisor(SupervisorArgs),
    Lease(LeaseArgs),
}

pub(crate) fn parse_internal_mode(
    arguments: impl IntoIterator<Item = OsString>,
) -> Result<Option<InternalMode>, String> {
    let mut arguments = arguments.into_iter();
    let _program = arguments.next();
    let Some(mode) = arguments.next() else {
        return Ok(None);
    };
    if mode == "--tun-core-lease" {
        let values = parse_exact_pairs(arguments, &["--socket"])?;
        let args = LeaseArgs {
            socket_path: values[0].clone().into(),
        };
        validate_lease_socket(&args.socket_path)?;
        return Ok(Some(InternalMode::Lease(args)));
    }
    if mode != "--tun-session-supervisor" {
        return Ok(None);
    }
    let values = parse_exact_pairs(
        arguments,
        &[
            "--socket",
            "--nonce-hash",
            "--app-pid",
            "--app-uid",
            "--mihomo",
            "--source-data-dir",
            "--privileged-data-dir",
            "--privileged-runtime-dir",
        ],
    )?;
    let args = SupervisorArgs {
        socket_path: values[0].clone().into(),
        nonce_hash: utf8(&values[1], "nonce hash")?,
        app_pid: parse_nonzero_u32(&values[2], "app pid")?,
        app_uid: parse_nonzero_u32(&values[3], "app uid")?,
        mihomo_executable: values[4].clone().into(),
        source_data_dir: values[5].clone().into(),
        privileged_data_dir: values[6].clone().into(),
        privileged_runtime_dir: values[7].clone().into(),
    };
    validate_session_layout(&args)?;
    Ok(Some(InternalMode::Supervisor(args)))
}

fn parse_exact_pairs(
    arguments: impl IntoIterator<Item = OsString>,
    expected: &[&str],
) -> Result<Vec<OsString>, String> {
    let arguments = arguments.into_iter().collect::<Vec<_>>();
    if arguments.len() != expected.len() * 2 {
        return Err("invalid fixed TUN internal-mode arguments".into());
    }
    let mut values = Vec::with_capacity(expected.len());
    for (pair, expected_name) in arguments.as_chunks::<2>().0.iter().zip(expected) {
        if pair[0] != *expected_name {
            return Err(format!("expected fixed TUN argument {expected_name}"));
        }
        values.push(pair[1].clone());
    }
    Ok(values)
}

fn utf8(value: &OsString, label: &str) -> Result<String, String> {
    value
        .clone()
        .into_string()
        .map_err(|_| format!("TUN {label} must be valid UTF-8"))
}
fn parse_nonzero_u32(value: &OsString, label: &str) -> Result<u32, String> {
    utf8(value, label)?
        .parse::<u32>()
        .ok()
        .filter(|value| *value != 0)
        .ok_or_else(|| format!("TUN {label} must be a non-zero integer"))
}

#[derive(Clone, Debug)]
pub(crate) struct PendingLease {
    pid: u32,
    token_hash: String,
    expires_at: Instant,
}

impl PendingLease {
    pub(crate) fn new(pid: u32, token: &str) -> Result<Self, String> {
        Self::new_at(pid, token, Instant::now())
    }
    pub(crate) fn new_at(pid: u32, token: &str, now: Instant) -> Result<Self, String> {
        if pid == 0 || token.len() != 64 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err("lease token must contain 256 bits of hex-encoded randomness".into());
        }
        Ok(Self {
            pid,
            token_hash: hash_proof(token),
            expires_at: now + LEASE_TOKEN_TTL,
        })
    }
    pub(crate) fn is_expired(&self) -> bool {
        Instant::now() > self.expires_at
    }

    pub(crate) fn matches_peer(&self, peer: PeerCredentials, expected_uid: u32) -> bool {
        !self.is_expired() && peer.uid == expected_uid && peer.pid == self.pid
    }
    pub(crate) fn consume(
        slot: &mut Option<Self>,
        peer: PeerCredentials,
        expected_uid: u32,
        claimed_pid: u32,
        claimed_uid: u32,
        token: &str,
    ) -> bool {
        Self::consume_at(
            slot,
            peer,
            expected_uid,
            claimed_pid,
            claimed_uid,
            token,
            Instant::now(),
        )
    }
    pub(crate) fn consume_at(
        slot: &mut Option<Self>,
        peer: PeerCredentials,
        expected_uid: u32,
        claimed_pid: u32,
        claimed_uid: u32,
        token: &str,
        now: Instant,
    ) -> bool {
        let Some(pending) = slot.as_ref() else {
            return false;
        };
        let matches = now <= pending.expires_at
            && peer.uid == expected_uid
            && claimed_uid == expected_uid
            && peer.pid == pending.pid
            && claimed_pid == pending.pid
            && proof_matches_hash(token, &pending.token_hash);
        if matches || now > pending.expires_at {
            *slot = None
        }
        matches
    }
}

pub(crate) fn validate_lease_socket(socket: &Path) -> Result<(), String> {
    let namespace = socket
        .parent()
        .ok_or_else(|| "TUN socket has no namespace".to_string())?;
    if socket.file_name().and_then(|value| value.to_str()) != Some(SOCKET_NAME)
        || namespace.parent() != Some(Path::new(ROOT_RUN_BASE))
        || !valid_namespace_name(
            namespace
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or_default(),
        )
    {
        return Err("TUN lease socket is outside the fixed root namespace".into());
    }
    Ok(())
}

fn valid_namespace_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("session-") else {
        return false;
    };
    let parts = rest.split('-').collect::<Vec<_>>();
    parts.len() == 3
        && parts[0].parse::<u32>().is_ok()
        && parts[1].parse::<u32>().is_ok()
        && parts[2].len() == 16
        && parts[2].bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(crate) fn validate_session_layout(args: &SupervisorArgs) -> Result<PathBuf, String> {
    validate_session_layout_beneath(args, Path::new(ROOT_RUN_BASE))
}
fn validate_session_layout_beneath(args: &SupervisorArgs, base: &Path) -> Result<PathBuf, String> {
    let namespace = args
        .socket_path
        .parent()
        .ok_or_else(|| "TUN socket has no namespace".to_string())?;
    let expected_prefix = format!("session-{}-{}-", args.app_uid, args.app_pid);
    let name = namespace
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    let random = name.strip_prefix(&expected_prefix).unwrap_or_default();
    if !base.is_absolute()
        || namespace.parent() != Some(base)
        || args.socket_path.file_name().and_then(|name| name.to_str()) != Some(SOCKET_NAME)
        || random.len() != 16
        || !random.bytes().all(|byte| byte.is_ascii_hexdigit())
        || args.privileged_data_dir != namespace.join("data")
        || args.privileged_runtime_dir != args.privileged_data_dir.join("runtime")
    {
        return Err("privileged TUN paths do not match the rederived fixed session layout".into());
    }
    Ok(namespace.to_path_buf())
}

pub(crate) fn create_session_tree(args: &SupervisorArgs) -> Result<PathBuf, String> {
    create_session_tree_beneath(args, Path::new(ROOT_RUN_BASE), 0)
}
fn create_session_tree_beneath(
    args: &SupervisorArgs,
    base: &Path,
    owner: u32,
) -> Result<PathBuf, String> {
    let namespace = validate_session_layout_beneath(args, base)?;
    validate_base(base, owner)?;
    if fs::symlink_metadata(&namespace).is_ok() {
        return Err("TUN session namespace already exists".into());
    }
    fs::create_dir(&namespace)
        .map_err(|error| format!("failed to atomically create TUN namespace: {error}"))?;
    let result = (|| {
        fs::set_permissions(&namespace, fs::Permissions::from_mode(0o711))
            .map_err(|error| error.to_string())?;
        fs::create_dir(&args.privileged_data_dir).map_err(|error| error.to_string())?;
        fs::set_permissions(&args.privileged_data_dir, fs::Permissions::from_mode(0o700))
            .map_err(|error| error.to_string())?;
        fs::create_dir(&args.privileged_runtime_dir).map_err(|error| error.to_string())?;
        fs::set_permissions(
            &args.privileged_runtime_dir,
            fs::Permissions::from_mode(0o700),
        )
        .map_err(|error| error.to_string())
    })();
    if let Err(error) = result {
        return Err(partial_session_creation_error(
            error,
            fs::remove_dir_all(&namespace).map_err(|cleanup| cleanup.to_string()),
        ));
    }
    Ok(namespace)
}

pub(crate) fn partial_session_creation_error(
    creation: String,
    cleanup: Result<(), String>,
) -> String {
    match cleanup {
        Ok(()) => creation,
        Err(cleanup) => {
            format!("{creation}; TUN session namespace cleanup is uncertain: {cleanup}")
        }
    }
}

fn validate_base(base: &Path, owner: u32) -> Result<(), String> {
    let metadata = fs::symlink_metadata(base)
        .map_err(|error| format!("fixed TUN run base is unavailable: {error}"))?;
    if metadata.file_type().is_symlink()
        || !metadata.is_dir()
        || metadata.uid() != owner
        || metadata.permissions().mode() & 0o022 != 0
    {
        return Err("fixed TUN run base has unsafe type, owner, or mode".into());
    }
    Ok(())
}

pub(crate) fn configure_socket_permissions(socket_path: &Path, app_uid: u32) -> Result<(), String> {
    let metadata = fs::symlink_metadata(socket_path).map_err(|error| error.to_string())?;
    if !metadata.file_type().is_socket() {
        return Err("TUN control path is not a Unix socket".into());
    }
    fs::set_permissions(socket_path, fs::Permissions::from_mode(0o600))
        .map_err(|error| error.to_string())?;
    let path = CString::new(socket_path.as_os_str().as_encoded_bytes())
        .map_err(|_| "socket path contains NUL".to_string())?;
    if unsafe { libc::chown(path.as_ptr(), app_uid, !0) } == -1 {
        return Err(format!(
            "failed to assign TUN socket ownership: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

pub(crate) fn args_from_launch(launch: &SupervisorLaunch) -> SupervisorArgs {
    SupervisorArgs {
        socket_path: launch.socket_path.clone(),
        nonce_hash: launch.nonce_hash.clone(),
        app_pid: launch.expected_app_pid,
        app_uid: launch.expected_app_uid,
        mihomo_executable: launch.paths.mihomo_executable.clone(),
        source_data_dir: launch.paths.source_data_dir.clone(),
        privileged_data_dir: launch.privileged_data_dir.clone(),
        privileged_runtime_dir: launch.privileged_runtime_dir.clone(),
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    pub(crate) fn validate_layout(args: &SupervisorArgs, base: &Path) -> Result<PathBuf, String> {
        validate_session_layout_beneath(args, base)
    }
    pub(crate) fn create_tree(
        args: &SupervisorArgs,
        base: &Path,
        owner: u32,
    ) -> Result<PathBuf, String> {
        create_session_tree_beneath(args, base, owner)
    }
}
