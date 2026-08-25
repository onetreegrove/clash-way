use super::{
    paths::FixedPaths,
    protocol::{self, ConnectionRole, HelloPhase, Message},
};
use sha2::{Digest, Sha256};
use std::{
    fmt,
    future::Future,
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    pin::Pin,
    process::Stdio,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex as StdMutex,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
    process::Command,
    sync::{oneshot, watch, Mutex},
    task::JoinHandle,
    time::{sleep, timeout},
};

const NONCE_BYTES: usize = 32;
const SESSION_NAMESPACE_RANDOM_BYTES: usize = 8;
const SOCKET_NAME: &str = "supervisor.sock";
const ROOT_RUN_BASE: &str = "/private/var/run/com.clash-way.app";
const OSASCRIPT_PATH: &str = "/usr/bin/osascript";
const READY_RETRY_DELAY: Duration = Duration::from_millis(10);
const DEFAULT_READY_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_OSASCRIPT_STDERR_BYTES: usize = 8 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SupervisorLaunch {
    pub(crate) paths: FixedPaths,
    pub(crate) socket_path: PathBuf,
    pub(crate) nonce_hash: String,
    pub(crate) expected_app_pid: u32,
    pub(crate) expected_app_uid: u32,
    pub(crate) privileged_data_dir: PathBuf,
    pub(crate) privileged_runtime_dir: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SessionPaths {
    pub(crate) namespace_dir: PathBuf,
    pub(crate) socket_path: PathBuf,
    pub(crate) privileged_data_dir: PathBuf,
    pub(crate) privileged_runtime_dir: PathBuf,
}

pub(crate) trait TunSessionPathStrategy: Send + Sync {
    fn derive(&self, app_pid: u32, app_uid: u32) -> Result<SessionPaths, String>;
}

#[derive(Default)]
pub(crate) struct RootRunPathStrategy;

impl TunSessionPathStrategy for RootRunPathStrategy {
    fn derive(&self, app_pid: u32, app_uid: u32) -> Result<SessionPaths, String> {
        let namespace_dir = Path::new(ROOT_RUN_BASE).join(format!(
            "session-{app_uid}-{app_pid}-{}",
            random_hex(SESSION_NAMESPACE_RANDOM_BYTES)?
        ));
        let privileged_data_dir = namespace_dir.join("data");
        Ok(SessionPaths {
            socket_path: namespace_dir.join(SOCKET_NAME),
            privileged_runtime_dir: privileged_data_dir.join("runtime"),
            privileged_data_dir,
            namespace_dir,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PeerCredentials {
    pub(crate) uid: u32,
    pub(crate) pid: u32,
}

pub(crate) trait PeerCredentialVerifier: Send + Sync {
    fn verify(&self, stream: &UnixStream) -> Result<PeerCredentials, String>;
}

#[derive(Default)]
pub(crate) struct MacPeerCredentialVerifier;

impl PeerCredentialVerifier for MacPeerCredentialVerifier {
    fn verify(&self, stream: &UnixStream) -> Result<PeerCredentials, String> {
        let descriptor = stream.as_raw_fd();
        let mut uid: libc::uid_t = 0;
        let mut gid: libc::gid_t = 0;
        if unsafe { libc::getpeereid(descriptor, &mut uid, &mut gid) } == -1 {
            return Err(format!(
                "getpeereid failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        let mut pid: libc::pid_t = 0;
        let mut length = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
        if unsafe {
            libc::getsockopt(
                descriptor,
                libc::SOL_LOCAL,
                libc::LOCAL_PEERPID,
                (&mut pid as *mut libc::pid_t).cast(),
                &mut length,
            )
        } == -1
        {
            return Err(format!(
                "LOCAL_PEERPID failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        if pid <= 0 {
            return Err("LOCAL_PEERPID returned an invalid process id".into());
        }
        Ok(PeerCredentials {
            uid,
            pid: pid as u32,
        })
    }
}

type AuthorizationFuture<'a> =
    Pin<Box<dyn Future<Output = Result<AuthorizationSession, AuthorizationError>> + Send + 'a>>;
type TerminationFuture<'a> = Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>>;

pub(crate) trait TunAuthorizationRunner: Send + Sync {
    fn launch<'a>(&'a self, launch: &'a SupervisorLaunch) -> AuthorizationFuture<'a>;

    fn terminate_and_reap<'a>(
        &'a self,
        session: &'a AuthorizationSession,
    ) -> TerminationFuture<'a> {
        Box::pin(session.terminate_and_reap())
    }
}

#[derive(Default)]
pub(crate) struct OsascriptAuthorizationRunner;

impl TunAuthorizationRunner for OsascriptAuthorizationRunner {
    fn launch<'a>(&'a self, launch: &'a SupervisorLaunch) -> AuthorizationFuture<'a> {
        Box::pin(async move {
            let script = authorization_script(launch)?;
            let mut child = Command::new(OSASCRIPT_PATH)
                .arg("-e")
                .arg(script)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .map_err(|error| {
                    log::warn!("failed to launch {OSASCRIPT_PATH}: {error}");
                    AuthorizationError::Launch(
                        "failed to start administrator authorization process".into(),
                    )
                })?;
            let mut stderr = child.stderr.take().ok_or_else(|| {
                log::warn!("failed to capture {OSASCRIPT_PATH} stderr");
                AuthorizationError::Launch(
                    "failed to capture administrator authorization errors".into(),
                )
            })?;
            let (exit_sender, exit_receiver) = watch::channel(None);
            let (cancel_sender, mut cancel_receiver) = oneshot::channel();
            let stderr_task = tokio::spawn(async move { read_bounded_stderr(&mut stderr).await });
            let task = tokio::spawn(async move {
                let status = tokio::select! {
                    status = child.wait() => status,
                    _ = &mut cancel_receiver => {
                        if let Err(error) = child.kill().await {
                            log::warn!(
                                "failed to terminate administrator authorization process: {error}"
                            );
                        }
                        child.wait().await
                    }
                };
                let stderr = match stderr_task.await {
                    Ok(stderr) => stderr,
                    Err(error) => {
                        log::warn!("failed to collect administrator authorization stderr: {error}");
                        String::new()
                    }
                };
                let outcome = classify_osascript_exit(status, &stderr);
                let _ = exit_sender.send(Some(outcome));
            });
            Ok(AuthorizationSession::managed(
                exit_receiver,
                cancel_sender,
                task,
            ))
        })
    }
}

async fn read_bounded_stderr<R: AsyncRead + Unpin>(reader: &mut R) -> String {
    let mut retained = Vec::new();
    let mut chunk = [0_u8; 1024];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(read) if retained.len() < MAX_OSASCRIPT_STDERR_BYTES => {
                let keep = read.min(MAX_OSASCRIPT_STDERR_BYTES - retained.len());
                retained.extend_from_slice(&chunk[..keep]);
            }
            Ok(_) => {}
        }
    }
    String::from_utf8_lossy(&retained).trim().to_string()
}

fn classify_osascript_exit(
    status: Result<std::process::ExitStatus, std::io::Error>,
    stderr: &str,
) -> AuthorizationExit {
    match status {
        Ok(status) if status.success() => AuthorizationExit::Completed,
        Ok(_) if is_osascript_cancellation(stderr) => AuthorizationExit::Cancelled,
        Ok(status) => {
            log::warn!(
                "administrator authorization process exited with {status}; stderr: {stderr:?}"
            );
            AuthorizationExit::Failed(
                "administrator authorization process failed before supervisor became ready".into(),
            )
        }
        Err(error) => {
            log::warn!("failed to wait for administrator authorization process: {error}");
            AuthorizationExit::Failed(
                "administrator authorization process failed before supervisor became ready".into(),
            )
        }
    }
}

fn is_osascript_cancellation(stderr: &str) -> bool {
    let stderr = stderr.trim();
    stderr.starts_with("execution error:") && stderr.ends_with("(-128)")
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum AuthorizationExit {
    Completed,
    Cancelled,
    Failed(String),
}

struct AuthorizationProcess {
    cancel: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
}

pub(crate) struct AuthorizationSession {
    exit: watch::Receiver<Option<AuthorizationExit>>,
    process: StdMutex<AuthorizationProcess>,
}

impl AuthorizationSession {
    fn managed(
        exit: watch::Receiver<Option<AuthorizationExit>>,
        cancel: oneshot::Sender<()>,
        task: JoinHandle<()>,
    ) -> Self {
        Self {
            exit,
            process: StdMutex::new(AuthorizationProcess {
                cancel: Some(cancel),
                task: Some(task),
            }),
        }
    }

    async fn wait_for_exit(&mut self) -> AuthorizationExit {
        loop {
            if let Some(exit) = self.exit.borrow().clone() {
                return exit;
            }
            if self.exit.changed().await.is_err() {
                return AuthorizationExit::Failed(
                    "authorization runner closed without an exit result".into(),
                );
            }
        }
    }

    async fn terminate_and_reap(&self) -> Result<(), String> {
        let (cancel, task) = {
            let mut process = self
                .process
                .lock()
                .map_err(|_| "authorization process state lock was poisoned".to_string())?;
            (process.cancel.take(), process.task.take())
        };
        if let Some(cancel) = cancel {
            let _ = cancel.send(());
        }
        if let Some(task) = task {
            task.await
                .map_err(|error| format!("authorization cleanup task failed: {error}"))?;
        }
        Ok(())
    }
}

impl Drop for AuthorizationSession {
    fn drop(&mut self) {
        let process = self
            .process
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(cancel) = process.cancel.take() {
            let _ = cancel.send(());
        }
        if let Some(task) = process.task.take() {
            task.abort();
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AuthorizationError {
    Launch(String),
    Cancelled,
    TimedOut,
    Handshake(String),
    PathPolicy(String),
}

impl fmt::Display for AuthorizationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Launch(error) => write!(formatter, "TUN authorization failed: {error}"),
            Self::Cancelled => write!(formatter, "TUN administrator authorization was cancelled"),
            Self::TimedOut => write!(formatter, "TUN administrator authorization timed out"),
            Self::Handshake(error) => write!(formatter, "TUN supervisor handshake failed: {error}"),
            Self::PathPolicy(error) => {
                write!(formatter, "TUN path policy rejected the session: {error}")
            }
        }
    }
}

pub(crate) struct TunSession {
    authorization: AuthorizationSession,
    control: Mutex<BufReader<UnixStream>>,
    invalidated: AtomicBool,
    next_request_id: AtomicU64,
    pub(crate) launch: SupervisorLaunch,
}

impl TunSession {
    pub(crate) fn socket_path(&self) -> &Path {
        &self.launch.socket_path
    }

    pub(crate) fn next_request_id(&self) -> u64 {
        loop {
            let request_id = self.next_request_id.fetch_add(1, Ordering::Relaxed);
            if request_id != 0 {
                return request_id;
            }
        }
    }

    async fn is_live(&self) -> bool {
        if self.invalidated.load(Ordering::Acquire) {
            return false;
        }
        if self.authorization.exit.borrow().is_some() {
            return false;
        }
        let control = self.control.lock().await;
        let descriptor = control.get_ref().as_raw_fd();
        let mut byte = 0_u8;
        let result = unsafe {
            libc::recv(
                descriptor,
                (&mut byte as *mut u8).cast(),
                1,
                libc::MSG_PEEK | libc::MSG_DONTWAIT,
            )
        };
        if result == 0 {
            return false;
        }
        let socket_is_live =
            result > 0 || std::io::Error::last_os_error().kind() == std::io::ErrorKind::WouldBlock;
        socket_is_live && !self.invalidated.load(Ordering::Acquire)
    }

    pub(crate) fn control(&self) -> &Mutex<BufReader<UnixStream>> {
        &self.control
    }

    pub(crate) async fn invalidate(&self) {
        self.invalidated.store(true, Ordering::Release);
        let mut control = self.control.lock().await;
        let _ = control.get_mut().shutdown().await;
    }
}

pub(crate) struct TunSessionInitializer<
    R: TunAuthorizationRunner,
    P: TunSessionPathStrategy,
    V: PeerCredentialVerifier,
> {
    runner: Arc<R>,
    path_strategy: Arc<P>,
    peer_verifier: Arc<V>,
    ready_timeout: Duration,
    session: Mutex<Option<Arc<TunSession>>>,
}

impl<R: TunAuthorizationRunner, P: TunSessionPathStrategy, V: PeerCredentialVerifier>
    TunSessionInitializer<R, P, V>
{
    pub(crate) fn new(runner: Arc<R>, path_strategy: Arc<P>, peer_verifier: Arc<V>) -> Self {
        Self::with_timeout(runner, path_strategy, peer_verifier, DEFAULT_READY_TIMEOUT)
    }

    pub(crate) fn with_timeout(
        runner: Arc<R>,
        path_strategy: Arc<P>,
        peer_verifier: Arc<V>,
        ready_timeout: Duration,
    ) -> Self {
        Self {
            runner,
            path_strategy,
            peer_verifier,
            ready_timeout,
            session: Mutex::new(None),
        }
    }

    pub(crate) async fn ensure_initialized(
        &self,
        paths: FixedPaths,
    ) -> Result<Arc<TunSession>, AuthorizationError> {
        let mut stored = self.session.lock().await;
        if let Some(session) = stored.as_ref() {
            if session.is_live().await {
                return Ok(session.clone());
            }
            if let Err(error) = self.runner.terminate_and_reap(&session.authorization).await {
                log::warn!("failed to clean up dead TUN authorization session: {error}");
                return Err(AuthorizationError::Launch(
                    "failed to clean up the previous administrator authorization process".into(),
                ));
            }
            *stored = None;
        }
        let session = Arc::new(self.initialize(paths).await?);
        *stored = Some(session.clone());
        Ok(session)
    }

    pub(crate) async fn current_session(&self) -> Option<Arc<TunSession>> {
        let session = self.session.lock().await.clone()?;
        if session.is_live().await {
            Some(session)
        } else {
            None
        }
    }

    pub(crate) async fn has_live_session(&self) -> bool {
        let stored = self.session.lock().await;
        match stored.as_ref() {
            Some(session) => session.is_live().await,
            None => false,
        }
    }

    pub(crate) async fn shutdown(&self) -> Result<(), String> {
        let session = self.session.lock().await.take();
        let Some(session) = session else {
            return Ok(());
        };
        session.invalidate().await;
        self.runner.terminate_and_reap(&session.authorization).await
    }

    async fn initialize(&self, paths: FixedPaths) -> Result<TunSession, AuthorizationError> {
        let expected_app_pid = std::process::id();
        let expected_app_uid = unsafe { libc::geteuid() };
        let session_paths = self
            .path_strategy
            .derive(expected_app_pid, expected_app_uid)
            .map_err(AuthorizationError::PathPolicy)?;
        let nonce = random_hex(NONCE_BYTES).map_err(AuthorizationError::Launch)?;
        let launch = SupervisorLaunch {
            paths,
            socket_path: session_paths.socket_path,
            nonce_hash: hash_proof(&nonce),
            expected_app_pid,
            expected_app_uid,
            privileged_data_dir: session_paths.privileged_data_dir,
            privileged_runtime_dir: session_paths.privileged_runtime_dir,
        };
        let mut authorization = self.runner.launch(&launch).await?;
        let initialization = match timeout(self.ready_timeout, async {
            tokio::select! {
                control = authenticate_control(&launch, &nonce, self.peer_verifier.as_ref()) => {
                    control
                }
                exit = authorization.wait_for_exit() => {
                    match exit {
                        AuthorizationExit::Cancelled => Err(AuthorizationError::Cancelled),
                        AuthorizationExit::Completed => Err(AuthorizationError::Handshake(
                            "authorized supervisor exited before becoming ready".into(),
                        )),
                        AuthorizationExit::Failed(error) => Err(AuthorizationError::Launch(error)),
                    }
                }
            }
        })
        .await
        {
            Ok(result) => result,
            Err(_) => Err(AuthorizationError::TimedOut),
        };
        match initialization {
            Ok(control) => Ok(TunSession {
                authorization,
                control: Mutex::new(control),
                invalidated: AtomicBool::new(false),
                next_request_id: AtomicU64::new(2),
                launch,
            }),
            Err(error) => {
                if let Err(cleanup_error) = self.runner.terminate_and_reap(&authorization).await {
                    log::warn!(
                        "failed to clean up TUN authorization after initialization error: {cleanup_error}"
                    );
                }
                Err(error)
            }
        }
    }
}

async fn authenticate_control(
    launch: &SupervisorLaunch,
    nonce: &str,
    peer_verifier: &dyn PeerCredentialVerifier,
) -> Result<BufReader<UnixStream>, AuthorizationError> {
    let mut stream = loop {
        match UnixStream::connect(&launch.socket_path).await {
            Ok(stream) => break stream,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                ) =>
            {
                sleep(READY_RETRY_DELAY).await;
            }
            Err(error) => {
                return Err(AuthorizationError::Handshake(format!(
                    "failed to connect to {}: {error}",
                    launch.socket_path.display()
                )));
            }
        }
    };
    // The nonce is secret authentication material. Verify the kernel-reported root peer
    // before placing it on the socket, then bind the ready envelope to that same PID.
    let peer = peer_verifier.verify(&stream).map_err(|error| {
        AuthorizationError::Handshake(format!("failed to verify supervisor peer: {error}"))
    })?;
    if peer.uid != 0 {
        return Err(AuthorizationError::Handshake(format!(
            "refused to send control nonce to non-root peer uid {}",
            peer.uid
        )));
    }
    let hello = Message::Hello {
        version: protocol::PROTOCOL_VERSION,
        request_id: 1,
        phase: HelloPhase::Authenticate,
        role: ConnectionRole::Control,
        nonce: Some(nonce.to_string()),
        lease_token: None,
        client_pid: launch.expected_app_pid,
        app_uid: launch.expected_app_uid,
        supervisor_pid: None,
    };
    stream
        .write_all(&protocol::encode(&hello).map_err(AuthorizationError::Handshake)?)
        .await
        .map_err(|error| {
            AuthorizationError::Handshake(format!("failed to send control hello: {error}"))
        })?;
    let mut reader = BufReader::new(stream);
    let response = protocol::read_handshake(&mut reader)
        .await
        .map_err(AuthorizationError::Handshake)?;
    match response {
        Message::Hello {
            request_id: 1,
            phase: HelloPhase::Ready,
            role: ConnectionRole::Control,
            nonce: None,
            lease_token: None,
            client_pid,
            app_uid,
            supervisor_pid: Some(supervisor_pid),
            ..
        } if client_pid == launch.expected_app_pid
            && app_uid == launch.expected_app_uid
            && supervisor_pid == peer.pid =>
        {
            Ok(reader)
        }
        Message::Error {
            request_id: 1,
            code,
            message,
            ..
        } => Err(AuthorizationError::Handshake(format!(
            "supervisor returned {code:?}: {message}"
        ))),
        Message::Error { request_id, .. } => Err(AuthorizationError::Handshake(format!(
            "supervisor protocol error: response request id {request_id} did not match 1"
        ))),
        _ => Err(AuthorizationError::Handshake(
            "supervisor returned a malformed control ready message".into(),
        )),
    }
}

fn authorization_script(launch: &SupervisorLaunch) -> Result<String, AuthorizationError> {
    let arguments = [
        launch.paths.application_executable.clone(),
        PathBuf::from("--tun-session-supervisor"),
        PathBuf::from("--socket"),
        launch.socket_path.clone(),
        PathBuf::from("--nonce-hash"),
        PathBuf::from(&launch.nonce_hash),
        PathBuf::from("--app-pid"),
        PathBuf::from(launch.expected_app_pid.to_string()),
        PathBuf::from("--app-uid"),
        PathBuf::from(launch.expected_app_uid.to_string()),
        PathBuf::from("--mihomo"),
        launch.paths.mihomo_executable.clone(),
        PathBuf::from("--source-data-dir"),
        launch.paths.source_data_dir.clone(),
        PathBuf::from("--privileged-data-dir"),
        launch.privileged_data_dir.clone(),
        PathBuf::from("--privileged-runtime-dir"),
        launch.privileged_runtime_dir.clone(),
    ];
    let quoted = arguments
        .iter()
        .map(|argument| shell_quote(argument))
        .collect::<Result<Vec<_>, _>>()?
        .join(" ");
    let command = format!("exec {quoted}");
    Ok(format!(
        "do shell script \"{}\" with administrator privileges",
        command.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

fn shell_quote(path: &Path) -> Result<String, AuthorizationError> {
    let value = path.to_str().ok_or_else(|| {
        AuthorizationError::PathPolicy(format!(
            "fixed launch value is not valid UTF-8: {}",
            path.display()
        ))
    })?;
    if value.chars().any(|character| character.is_control()) {
        return Err(AuthorizationError::PathPolicy(format!(
            "fixed launch value contains control characters: {}",
            path.display()
        )));
    }
    Ok(format!("'{}'", value.replace('\'', "'\"'\"'")))
}

fn random_hex(bytes: usize) -> Result<String, String> {
    let mut random = vec![0_u8; bytes];
    getrandom::getrandom(&mut random)
        .map_err(|error| format!("failed to generate TUN session randomness: {error}"))?;
    Ok(random.iter().map(|byte| format!("{byte:02x}")).collect())
}

pub(crate) fn hash_proof(proof: &str) -> String {
    let digest = Sha256::digest(proof.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(crate) fn proof_matches_hash(proof: &str, expected_hash: &str) -> bool {
    let actual = hash_proof(proof);
    if actual.len() != expected_hash.len() {
        return false;
    }
    actual
        .as_bytes()
        .iter()
        .zip(expected_hash.as_bytes())
        .fold(0_u8, |difference, (left, right)| {
            difference | (left ^ right)
        })
        == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tun::paths;
    use std::{
        fs,
        os::unix::{fs::PermissionsExt, process::ExitStatusExt},
        sync::atomic::{AtomicUsize, Ordering},
    };
    use tokio::net::UnixListener;

    fn short_tempdir() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("cw-tun-")
            .tempdir_in("/private/tmp")
            .unwrap()
    }

    fn fixed_paths(root: &Path) -> FixedPaths {
        let app = root.join("Clash Way");
        let mihomo = root.join("mihomo");
        let data = root.join("data");
        fs::write(&app, b"app").unwrap();
        fs::write(&mihomo, b"mihomo").unwrap();
        fs::set_permissions(&app, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&mihomo, fs::Permissions::from_mode(0o755)).unwrap();
        paths::resolve_for_paths(&app, &mihomo, &data).unwrap()
    }

    struct FakePathStrategy {
        root: PathBuf,
        sequence: AtomicUsize,
    }

    impl TunSessionPathStrategy for FakePathStrategy {
        fn derive(&self, _app_pid: u32, _app_uid: u32) -> Result<SessionPaths, String> {
            let namespace_dir = self.root.join(format!(
                "fake-root-session-{}",
                self.sequence.fetch_add(1, Ordering::SeqCst)
            ));
            fs::create_dir_all(&namespace_dir).map_err(|error| error.to_string())?;
            let privileged_data_dir = namespace_dir.join("data");
            Ok(SessionPaths {
                socket_path: namespace_dir.join(SOCKET_NAME),
                privileged_runtime_dir: privileged_data_dir.join("runtime"),
                privileged_data_dir,
                namespace_dir,
            })
        }
    }

    #[derive(Clone, Copy)]
    struct FakePeerVerifier {
        credentials: PeerCredentials,
    }

    impl PeerCredentialVerifier for FakePeerVerifier {
        fn verify(&self, _stream: &UnixStream) -> Result<PeerCredentials, String> {
            Ok(self.credentials)
        }
    }

    fn fake_path_strategy(root: &Path) -> Arc<FakePathStrategy> {
        Arc::new(FakePathStrategy {
            root: root.to_path_buf(),
            sequence: AtomicUsize::new(0),
        })
    }

    fn root_peer() -> Arc<FakePeerVerifier> {
        Arc::new(FakePeerVerifier {
            credentials: PeerCredentials { uid: 0, pid: 42 },
        })
    }

    #[derive(Clone, Copy, Debug)]
    enum FakeBehavior {
        Ready,
        ReadyWithLeaseControl,
        Malformed,
        ReadyThenExit,
        WrongIdentity,
        WrongErrorRequestId,
        Cancelled,
        Silent,
    }

    struct FakeRunner {
        launches: AtomicUsize,
        cleanups: AtomicUsize,
        behavior: FakeBehavior,
    }

    impl FakeRunner {
        fn new(behavior: FakeBehavior) -> Self {
            Self {
                launches: AtomicUsize::new(0),
                cleanups: AtomicUsize::new(0),
                behavior,
            }
        }
    }

    impl TunAuthorizationRunner for FakeRunner {
        fn launch<'a>(&'a self, launch: &'a SupervisorLaunch) -> AuthorizationFuture<'a> {
            Box::pin(async move {
                self.launches.fetch_add(1, Ordering::SeqCst);
                let (sender, receiver) = watch::channel(None);
                let background_task = match self.behavior {
                    FakeBehavior::Cancelled => {
                        sender.send(Some(AuthorizationExit::Cancelled)).unwrap();
                        None
                    }
                    FakeBehavior::Silent => None,
                    behavior => {
                        let socket = launch.socket_path.clone();
                        let expected_hash = launch.nonce_hash.clone();
                        let app_pid = launch.expected_app_pid;
                        let app_uid = launch.expected_app_uid;
                        let exit_sender = sender.clone();
                        Some(tokio::spawn(async move {
                            let listener = UnixListener::bind(socket).unwrap();
                            let (stream, _) = listener.accept().await.unwrap();
                            let mut reader = BufReader::new(stream);
                            let request = protocol::read_handshake(&mut reader).await.unwrap();
                            match request {
                                Message::Hello {
                                    request_id: 1,
                                    phase: HelloPhase::Authenticate,
                                    role: ConnectionRole::Control,
                                    nonce: Some(proof),
                                    lease_token: None,
                                    client_pid: request_pid,
                                    app_uid: request_uid,
                                    supervisor_pid: None,
                                    ..
                                } => {
                                    assert_eq!(hash_proof(&proof), expected_hash);
                                    assert_eq!(request_pid, app_pid);
                                    assert_eq!(request_uid, app_uid);
                                }
                                other => panic!("unexpected control request: {other:?}"),
                            }
                            let response = match behavior {
                                FakeBehavior::Ready
                                | FakeBehavior::ReadyWithLeaseControl
                                | FakeBehavior::ReadyThenExit => {
                                    protocol::encode(&Message::Hello {
                                        version: protocol::PROTOCOL_VERSION,
                                        request_id: 1,
                                        phase: HelloPhase::Ready,
                                        role: ConnectionRole::Control,
                                        nonce: None,
                                        lease_token: None,
                                        client_pid: app_pid,
                                        app_uid,
                                        supervisor_pid: Some(42),
                                    })
                                    .unwrap()
                                }
                                FakeBehavior::WrongIdentity => protocol::encode(&Message::Hello {
                                    version: protocol::PROTOCOL_VERSION,
                                    request_id: 1,
                                    phase: HelloPhase::Ready,
                                    role: ConnectionRole::Control,
                                    nonce: None,
                                    lease_token: None,
                                    client_pid: app_pid,
                                    app_uid,
                                    supervisor_pid: Some(43),
                                })
                                .unwrap(),
                                FakeBehavior::WrongErrorRequestId => {
                                    protocol::encode(&Message::Error {
                                        version: protocol::PROTOCOL_VERSION,
                                        request_id: 99,
                                        code: protocol::ErrorCode::Unauthorized,
                                        message: "sanitized".into(),
                                    })
                                    .unwrap()
                                }
                                FakeBehavior::Malformed => b"{not-json}\n".to_vec(),
                                _ => unreachable!(),
                            };
                            reader.get_mut().write_all(&response).await.unwrap();
                            if matches!(behavior, FakeBehavior::ReadyThenExit) {
                                sleep(Duration::from_millis(10)).await;
                                exit_sender
                                    .send(Some(AuthorizationExit::Failed(
                                        "supervisor exited".into(),
                                    )))
                                    .unwrap();
                            } else if matches!(behavior, FakeBehavior::ReadyWithLeaseControl) {
                                let mut token_sequence = 0_u64;
                                loop {
                                    match protocol::read(&mut reader).await {
                                        Ok(Message::PrepareLease {
                                            request_id,
                                            lease_pid,
                                            ..
                                        }) => {
                                            assert!(lease_pid > 1);
                                            token_sequence += 1;
                                            reader
                                                .get_mut()
                                                .write_all(
                                                    &protocol::encode(&Message::LeasePrepared {
                                                        version: protocol::PROTOCOL_VERSION,
                                                        request_id,
                                                        lease_token: format!(
                                                            "{token_sequence:064x}"
                                                        ),
                                                    })
                                                    .unwrap(),
                                                )
                                                .await
                                                .unwrap();
                                        }
                                        Ok(Message::Stop { .. }) => {}
                                        Err(_) => break,
                                        Ok(other) => {
                                            panic!("unexpected lease control request: {other:?}")
                                        }
                                    }
                                }
                            } else {
                                std::future::pending::<()>().await;
                            }
                        }))
                    }
                };
                let (cancel_sender, mut cancel_receiver) = oneshot::channel();
                let task = tokio::spawn(async move {
                    let _keepalive = sender;
                    match background_task {
                        Some(mut background_task) => {
                            tokio::select! {
                                _ = &mut background_task => {}
                                _ = &mut cancel_receiver => {
                                    background_task.abort();
                                    let _ = background_task.await;
                                }
                            }
                        }
                        None => {
                            let _ = cancel_receiver.await;
                        }
                    }
                });
                Ok(AuthorizationSession::managed(receiver, cancel_sender, task))
            })
        }

        fn terminate_and_reap<'a>(
            &'a self,
            session: &'a AuthorizationSession,
        ) -> TerminationFuture<'a> {
            Box::pin(async move {
                self.cleanups.fetch_add(1, Ordering::SeqCst);
                session.terminate_and_reap().await
            })
        }
    }

    fn initializer(
        runner: Arc<FakeRunner>,
        parent: &Path,
        ready_timeout: Duration,
    ) -> TunSessionInitializer<FakeRunner, FakePathStrategy, FakePeerVerifier> {
        TunSessionInitializer::with_timeout(
            runner,
            fake_path_strategy(parent),
            root_peer(),
            ready_timeout,
        )
    }

    #[test]
    fn command_uses_absolute_osascript_contract_and_nonce_hash_only() {
        let root = short_tempdir();
        let paths = fixed_paths(root.path());
        let raw_nonce = "raw-secret-must-not-be-in-command-line";
        let launch = SupervisorLaunch {
            paths,
            socket_path: root.path().join("socket with ' quote"),
            nonce_hash: hash_proof(raw_nonce),
            expected_app_pid: 123,
            expected_app_uid: 501,
            privileged_data_dir: root.path().join("root data"),
            privileged_runtime_dir: root.path().join("root data/runtime"),
        };
        let script = authorization_script(&launch).unwrap();
        assert_eq!(OSASCRIPT_PATH, "/usr/bin/osascript");
        assert!(script.starts_with("do shell script \"exec '"));
        assert!(script.contains("'--tun-session-supervisor'"));
        assert!(script.contains("'--nonce-hash'"));
        assert!(script.contains(&launch.nonce_hash));
        assert!(!script.contains(raw_nonce));
        assert!(!script.contains("chown"));
        assert!(!script.contains("chmod"));
        assert!(script.ends_with("with administrator privileges"));
    }

    #[test]
    fn shell_quoting_rejects_control_characters() {
        let error = shell_quote(Path::new("bad\npath")).unwrap_err();
        assert!(matches!(error, AuthorizationError::PathPolicy(_)));
    }

    #[test]
    fn osascript_exit_classification_only_accepts_the_apple_cancellation_shape() {
        let failure_status = || Ok(std::process::ExitStatus::from_raw(1 << 8));
        assert_eq!(
            classify_osascript_exit(failure_status(), "execution error: User canceled. (-128)",),
            AuthorizationExit::Cancelled
        );

        for raw_stderr in [
            "supervisor mentioned (-128) while rejecting arguments",
            "User canceled",
            "supervisor rejected fixed arguments",
        ] {
            let failed = classify_osascript_exit(failure_status(), raw_stderr);
            assert_eq!(
                failed,
                AuthorizationExit::Failed(
                    "administrator authorization process failed before supervisor became ready"
                        .into()
                )
            );
            if let AuthorizationExit::Failed(message) = failed {
                assert!(!message.contains(raw_stderr));
            }
        }
    }

    #[tokio::test]
    async fn authenticated_control_handshake_keeps_one_session() {
        let root = short_tempdir();
        let paths = fixed_paths(root.path());
        let runner = Arc::new(FakeRunner::new(FakeBehavior::Ready));
        let state = initializer(runner.clone(), root.path(), Duration::from_millis(250));
        let session = state.ensure_initialized(paths).await.unwrap();

        assert!(session.socket_path().ends_with(SOCKET_NAME));
        assert!(session.is_live().await);
        assert_eq!(runner.launches.load(Ordering::SeqCst), 1);
        assert!(session
            .launch
            .privileged_data_dir
            .starts_with(session.socket_path().parent().unwrap()));
        assert!(session
            .launch
            .privileged_runtime_dir
            .starts_with(&session.launch.privileged_data_dir));
        assert_eq!(session.next_request_id(), 2);
        let _control = session.control().lock().await;
    }

    #[tokio::test]
    async fn cancellation_is_typed_and_never_invokes_real_osascript() {
        let root = short_tempdir();
        let paths = fixed_paths(root.path());
        let runner = Arc::new(FakeRunner::new(FakeBehavior::Cancelled));
        let error = initializer(runner.clone(), root.path(), Duration::from_millis(100))
            .ensure_initialized(paths)
            .await
            .err()
            .unwrap();
        assert_eq!(error, AuthorizationError::Cancelled);
        assert_eq!(runner.cleanups.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn timeout_allows_retry_without_a_user_owned_production_namespace() {
        let root = short_tempdir();
        let paths = fixed_paths(root.path());
        let runner = Arc::new(FakeRunner::new(FakeBehavior::Silent));
        let state = initializer(runner.clone(), root.path(), Duration::from_millis(30));
        for _ in 0..2 {
            assert_eq!(
                state.ensure_initialized(paths.clone()).await.err().unwrap(),
                AuthorizationError::TimedOut
            );
        }
        assert_eq!(runner.launches.load(Ordering::SeqCst), 2);
        assert_eq!(runner.cleanups.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn malformed_and_wrong_identity_ready_messages_are_rejected() {
        for behavior in [
            FakeBehavior::Malformed,
            FakeBehavior::WrongIdentity,
            FakeBehavior::WrongErrorRequestId,
        ] {
            let root = short_tempdir();
            let paths = fixed_paths(root.path());
            let runner = Arc::new(FakeRunner::new(behavior));
            let error = initializer(runner.clone(), root.path(), Duration::from_millis(250))
                .ensure_initialized(paths)
                .await
                .err()
                .unwrap();
            assert!(
                matches!(error, AuthorizationError::Handshake(_)),
                "unexpected error for {behavior:?}: {error:?}"
            );
            assert_eq!(runner.cleanups.load(Ordering::SeqCst), 1);
        }
    }

    #[tokio::test]
    async fn concurrent_initialization_launches_authorization_once() {
        let root = short_tempdir();
        let paths = fixed_paths(root.path());
        let runner = Arc::new(FakeRunner::new(FakeBehavior::Ready));
        let state = Arc::new(initializer(
            runner.clone(),
            root.path(),
            Duration::from_millis(250),
        ));
        let first = {
            let state = state.clone();
            let paths = paths.clone();
            tokio::spawn(async move { state.ensure_initialized(paths).await.unwrap() })
        };
        let second = {
            let state = state.clone();
            tokio::spawn(async move { state.ensure_initialized(paths).await.unwrap() })
        };
        let first = first.await.unwrap();
        let second = second.await.unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(runner.launches.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn production_path_strategy_only_derives_a_root_owned_namespace() {
        let paths = RootRunPathStrategy
            .derive(std::process::id(), unsafe { libc::geteuid() })
            .unwrap();
        assert!(paths.namespace_dir.starts_with(ROOT_RUN_BASE));
        assert_eq!(paths.socket_path, paths.namespace_dir.join(SOCKET_NAME));
        assert!(!paths.namespace_dir.exists());
    }

    #[tokio::test]
    async fn non_root_peer_is_rejected_before_nonce_is_written() {
        let root = short_tempdir();
        let paths = fixed_paths(root.path());
        let socket_path = root.path().join("peer-check.sock");
        let listener = UnixListener::bind(&socket_path).unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut byte = [0_u8; 1];
            stream.read(&mut byte).await.unwrap()
        });
        let launch = SupervisorLaunch {
            paths,
            socket_path,
            nonce_hash: hash_proof("secret"),
            expected_app_pid: std::process::id(),
            expected_app_uid: unsafe { libc::geteuid() },
            privileged_data_dir: root.path().join("data"),
            privileged_runtime_dir: root.path().join("data/runtime"),
        };
        let verifier = FakePeerVerifier {
            credentials: PeerCredentials { uid: 501, pid: 42 },
        };
        let error = authenticate_control(&launch, "secret", &verifier)
            .await
            .err()
            .unwrap();
        assert!(
            matches!(error, AuthorizationError::Handshake(message) if message.contains("non-root"))
        );
        assert_eq!(server.await.unwrap(), 0);
    }

    #[tokio::test]
    async fn exited_ready_session_is_atomically_reauthorized() {
        let root = short_tempdir();
        let paths = fixed_paths(root.path());
        let runner = Arc::new(FakeRunner::new(FakeBehavior::ReadyThenExit));
        let state = initializer(runner.clone(), root.path(), Duration::from_millis(250));
        let first = state.ensure_initialized(paths.clone()).await.unwrap();
        for _ in 0..20 {
            if !first.is_live().await {
                break;
            }
            sleep(Duration::from_millis(5)).await;
        }
        assert!(!first.is_live().await);

        let second = state.ensure_initialized(paths).await.unwrap();
        assert!(!Arc::ptr_eq(&first, &second));
        assert_eq!(runner.launches.load(Ordering::SeqCst), 2);
        assert_eq!(runner.cleanups.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn locally_invalidated_session_is_never_reused() {
        let root = short_tempdir();
        let paths = fixed_paths(root.path());
        let runner = Arc::new(FakeRunner::new(FakeBehavior::Ready));
        let state = initializer(runner.clone(), root.path(), Duration::from_millis(250));
        let first = state.ensure_initialized(paths.clone()).await.unwrap();

        first.invalidate().await;
        assert!(!first.is_live().await);

        let second = state.ensure_initialized(paths).await.unwrap();
        assert!(!Arc::ptr_eq(&first, &second));
        assert_eq!(runner.launches.load(Ordering::SeqCst), 2);
        assert_eq!(runner.cleanups.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn typed_endpoint_retries_reuse_one_authorized_supervisor() {
        let root = short_tempdir();
        let mut paths = fixed_paths(root.path());
        let lease = root.path().join("typed-endpoint-lease");
        fs::write(
            &lease,
            format!(
                "#!/bin/sh\ncat >/dev/null\nexit {}\n",
                crate::tun::lease::LeaseFailureKind::EndpointUnavailable.exit_code()
            ),
        )
        .unwrap();
        fs::set_permissions(&lease, fs::Permissions::from_mode(0o755)).unwrap();
        paths.application_executable = lease;

        let runner = Arc::new(FakeRunner::new(FakeBehavior::ReadyWithLeaseControl));
        let state = initializer(runner.clone(), root.path(), Duration::from_millis(250));
        let first = state.ensure_initialized(paths.clone()).await.unwrap();

        for attempt in 0..2 {
            let error = timeout(
                Duration::from_secs(2),
                crate::tun::client::spawn_lease(
                    &first,
                    format!("external-controller: 127.0.0.1:{}", 19000 + attempt),
                ),
            )
            .await
            .expect("fake typed lease launch timed out")
            .unwrap_err();
            assert!(error.is_typed_lease_failure());
            assert!(error.to_string().contains("EndpointUnavailable"));
            assert!(
                first.is_live().await,
                "attempt {attempt} invalidated session"
            );
        }

        let reused = state.ensure_initialized(paths).await.unwrap();
        assert!(Arc::ptr_eq(&first, &reused));
        assert_eq!(runner.launches.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn unknown_lease_exit_invalidates_the_authorized_supervisor() {
        let root = short_tempdir();
        let mut paths = fixed_paths(root.path());
        let lease = root.path().join("unknown-exit-lease");
        fs::write(&lease, "#!/bin/sh\ncat >/dev/null\nexit 77\n").unwrap();
        fs::set_permissions(&lease, fs::Permissions::from_mode(0o755)).unwrap();
        paths.application_executable = lease;

        let runner = Arc::new(FakeRunner::new(FakeBehavior::ReadyWithLeaseControl));
        let state = initializer(runner.clone(), root.path(), Duration::from_millis(250));
        let first = state.ensure_initialized(paths.clone()).await.unwrap();
        let error = timeout(
            Duration::from_secs(2),
            crate::tun::client::spawn_lease(&first, "external-controller: 127.0.0.1:19000".into()),
        )
        .await
        .expect("fake unknown lease launch timed out")
        .unwrap_err();
        assert!(error.to_string().contains("status"));
        assert!(!first.is_live().await);

        let replacement = state.ensure_initialized(paths).await.unwrap();
        assert!(!Arc::ptr_eq(&first, &replacement));
        assert_eq!(runner.launches.load(Ordering::SeqCst), 2);
    }
}
