// Windows shares the lifecycle error types without constructing lease failures.
#[cfg_attr(windows, allow(dead_code))]
mod privileged;
use crate::config::ConfigState;
pub(crate) use privileged::{LeaseFailureKind, SupervisorReloadError};
use serde::Serialize;
use serde_json::Value;
#[cfg(test)]
use std::sync::atomic::AtomicUsize;
use std::{
    fs::{self, OpenOptions},
    future::Future,
    io::Write,
    net::TcpListener,
    path::{Path, PathBuf},
    pin::Pin,
    process::Stdio,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex as StdMutex,
    },
    time::Duration,
};
use tauri::{AppHandle, Emitter, Manager, State};
use tokio::{
    process::Child,
    sync::{broadcast, Mutex, OwnedMutexGuard},
    time::{sleep, timeout},
};

const HEALTH_ATTEMPTS: usize = 20;
const HEALTH_DELAY: Duration = Duration::from_millis(100);
const VALIDATION_TIMEOUT: Duration = Duration::from_secs(2);
const PROCESS_TERM_TIMEOUT: Duration = Duration::from_millis(500);
#[cfg(all(target_os = "macos", not(test)))]
const PRIVILEGED_LEASE_STOP_TIMEOUT: Duration = Duration::from_secs(15);
#[cfg(all(target_os = "macos", test))]
const PRIVILEGED_LEASE_STOP_TIMEOUT: Duration = Duration::from_secs(2);
const START_ATTEMPTS: usize = 3;
const MAX_UNEXPECTED_RESTARTS: u8 = 3;
static RUNTIME_CANDIDATE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
fn consume_failure(counter: &AtomicUsize) -> bool {
    let order = Ordering::SeqCst;
    let mut remaining = counter.load(order);
    while remaining > 0 {
        match counter.compare_exchange(remaining, remaining - 1, order, order) {
            Ok(_) => return true,
            Err(actual) => remaining = actual,
        }
    }
    false
}

#[cfg(test)]
struct TestPause {
    reached: Arc<tokio::sync::Barrier>,
    resume: Arc<tokio::sync::Notify>,
}

#[derive(Debug)]
pub(crate) struct StagedRuntimeConfig {
    path: PathBuf,
}

/// A candidate that Mihomo accepted before a lifecycle operation is allowed to
/// disturb the currently healthy child. The controller address is regenerated
/// when the new child is started, so it is intentionally not retained here.
pub(crate) struct ValidatedRuntimeConfig {
    config: Value,
}

pub(crate) struct RuntimeConfigTransaction {
    previous_runtime: Option<Vec<u8>>,
    backup_path: Option<PathBuf>,
}

#[must_use = "a hot reload transaction must be committed or rolled back"]
pub(crate) struct HotReloadTransaction {
    kind: HotReloadTransactionKind,
    operation_guard: OwnedMutexGuard<()>,
}

enum HotReloadTransactionKind {
    Direct {
        runtime: RuntimeConfigTransaction,
        controller: ActiveController,
    },
    Privileged {
        runtime: RuntimeConfigTransaction,
        controller: ActiveController,
        previous_payload: String,
    },
}

impl std::fmt::Debug for HotReloadTransaction {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HotReloadTransaction")
            .finish_non_exhaustive()
    }
}

#[must_use = "an apply runtime transaction must be committed or rolled back"]
pub(crate) enum ApplyRuntimeTransaction {
    HotReload(HotReloadTransaction),
    DelayedRestart(DelayedRestartTransaction),
}

impl std::fmt::Debug for ApplyRuntimeTransaction {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ApplyRuntimeTransaction")
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub(crate) enum HotReloadBeginError {
    Restored(String),
    Uncertain(String),
}

#[derive(Debug)]
enum RestartLockedError {
    Stop(String),
    Start {
        message: String,
        lease_failure: Option<LeaseFailureKind>,
        cleanup_uncertain: bool,
    },
}

impl RestartLockedError {
    fn into_message(self) -> String {
        match self {
            Self::Stop(message) | Self::Start { message, .. } => message,
        }
    }

    fn lease_failure(&self) -> Option<LeaseFailureKind> {
        match self {
            Self::Stop(_) => None,
            Self::Start { lease_failure, .. } => *lease_failure,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreviousCoreMode {
    Running(CoreChildKind),
    Stopped,
}

#[must_use = "a delayed restart transaction must be committed or rolled back"]
pub(crate) struct DelayedRestartTransaction {
    previous_runtime: ValidatedRuntimeConfig,
    previous_mode: PreviousCoreMode,
    stopped_runtime: Option<RuntimeConfigTransaction>,
    operation_guard: OwnedMutexGuard<()>,
}

impl std::fmt::Debug for DelayedRestartTransaction {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DelayedRestartTransaction")
            .finish_non_exhaustive()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DelayedRestartBeginError {
    Restored {
        message: String,
        lease_failure: Option<LeaseFailureKind>,
    },
    Uncertain {
        message: String,
        lease_failure: Option<LeaseFailureKind>,
    },
}

impl DelayedRestartBeginError {
    fn restored(message: impl Into<String>) -> Self {
        Self::Restored {
            message: message.into(),
            lease_failure: None,
        }
    }

    fn uncertain(message: impl Into<String>, lease_failure: Option<LeaseFailureKind>) -> Self {
        Self::Uncertain {
            message: message.into(),
            lease_failure,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ApplyRuntimeBeginError {
    Restored {
        message: String,
        lease_failure: Option<LeaseFailureKind>,
    },
    Uncertain {
        message: String,
        lease_failure: Option<LeaseFailureKind>,
    },
}

impl ApplyRuntimeBeginError {
    fn restored(message: impl Into<String>) -> Self {
        Self::Restored {
            message: message.into(),
            lease_failure: None,
        }
    }
}

impl From<DelayedRestartBeginError> for ApplyRuntimeBeginError {
    fn from(error: DelayedRestartBeginError) -> Self {
        match error {
            DelayedRestartBeginError::Restored {
                message,
                lease_failure,
            } => Self::Restored {
                message,
                lease_failure,
            },
            DelayedRestartBeginError::Uncertain {
                message,
                lease_failure,
            } => Self::Uncertain {
                message,
                lease_failure,
            },
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct DelayedRestartRollbackError {
    pub(crate) message: String,
    pub(crate) uncertain: bool,
    pub(crate) lease_failure: Option<LeaseFailureKind>,
    pub(crate) snapshot: Box<CoreSnapshot>,
}

pub(crate) type ApplyRuntimeRollbackError = DelayedRestartRollbackError;

impl std::fmt::Display for DelayedRestartRollbackError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CoreStatus {
    Stopping,
    Stopped,
    Starting,
    Running,
    RestartPending,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CoreSnapshot {
    pub status: CoreStatus,
    pub data_dir: String,
    pub runtime_dir: String,
    pub runtime_config_path: String,
    pub restart_count: u8,
    pub last_error: Option<String>,
}

#[derive(Clone)]
pub(crate) struct ActiveController {
    pub(crate) url: String,
    pub(crate) secret: Option<String>,
    // It identifies the start attempt that atomically published this URL/secret pair.
    #[allow(dead_code)]
    pub(crate) generation: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ControllerStreamEvent {
    pub(crate) event: &'static str,
    pub(crate) payload: Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CoreChildKind {
    Direct,
    PrivilegedLease,
}

pub(crate) type PrivilegedLaunchFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Child, PrivilegedLaunchError>> + Send + 'a>>;
pub(crate) type PrivilegedReloadFuture<'a> =
    Pin<Box<dyn Future<Output = Result<u64, SupervisorReloadError>> + Send + 'a>>;

#[derive(Debug)]
pub(crate) struct PrivilegedLaunchError {
    lease_failure: Option<LeaseFailureKind>,
    message: String,
}

impl PrivilegedLaunchError {
    #[cfg(target_os = "macos")]
    pub(crate) fn from_lease_failure(
        failure: LeaseFailureKind,
        message: impl Into<String>,
    ) -> Self {
        Self {
            lease_failure: Some(failure),
            message: message.into(),
        }
    }

    fn is_endpoint_unavailable(&self) -> bool {
        self.lease_failure == Some(LeaseFailureKind::EndpointUnavailable)
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn is_typed_lease_failure(&self) -> bool {
        self.lease_failure.is_some()
    }
}

impl From<String> for PrivilegedLaunchError {
    fn from(message: String) -> Self {
        Self {
            lease_failure: None,
            message,
        }
    }
}

impl From<&str> for PrivilegedLaunchError {
    fn from(message: &str) -> Self {
        message.to_string().into()
    }
}

impl std::fmt::Display for PrivilegedLaunchError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

pub(crate) trait PrivilegedCoreLauncher: Send + Sync {
    fn spawn<'a>(&'a self, config: String) -> PrivilegedLaunchFuture<'a>;

    fn reload<'a>(&'a self, _config: String) -> PrivilegedReloadFuture<'a> {
        Box::pin(async {
            Err(SupervisorReloadError::Rejected(
                "the privileged launcher does not support supervisor reload".into(),
            ))
        })
    }
}
struct CoreInner {
    child: Option<Child>,
    child_kind: Option<CoreChildKind>,
    status: CoreStatus,
    controller_port: Option<u16>,
    restart_count: u8,
    last_error: Option<String>,
    generation: u64,
    active_controller: Option<ActiveController>,
    last_start_failure: Option<CoreStartFailure>,
}

#[derive(Clone, Copy, Debug, Default)]
struct CoreStartFailure {
    lease_failure: Option<LeaseFailureKind>,
    cleanup_uncertain: bool,
}

#[derive(Clone)]
pub struct CoreState {
    data_dir: PathBuf,
    runtime_dir: PathBuf,
    runtime_config_path: PathBuf,
    sidecar_path: PathBuf,
    privileged_launcher: Option<Arc<dyn PrivilegedCoreLauncher>>,
    inner: Arc<Mutex<CoreInner>>,
    operation_lock: Arc<Mutex<()>>,
    closing: Arc<AtomicBool>,
    state_events: broadcast::Sender<CoreSnapshot>,
    resource_events: broadcast::Sender<bool>,
    controller_stream_events: broadcast::Sender<ControllerStreamEvent>,
    controller_stream_shutdown: broadcast::Sender<()>,
    event_ledger: Arc<StdMutex<Option<CoreSnapshot>>>,
    app_handle: Option<AppHandle>,
    #[cfg(test)]
    operation_pause: Arc<Mutex<Option<Arc<tokio::sync::Barrier>>>>,
    #[cfg(test)]
    restart_validation_pause: Arc<Mutex<Option<TestPause>>>,
    #[cfg(test)]
    delayed_rollback_pause: Arc<Mutex<Option<TestPause>>>,
    #[cfg(test)]
    skip_health_check: Arc<AtomicBool>,
    #[cfg(test)]
    delay_health_commit: Arc<AtomicBool>,
    #[cfg(test)]
    forced_health_failures: Arc<AtomicUsize>,
}

impl CoreState {
    pub(crate) fn new(
        data_root: PathBuf,
        sidecar_path: PathBuf,
        app_handle: Option<AppHandle>,
        privileged_launcher: Option<Arc<dyn PrivilegedCoreLauncher>>,
    ) -> Self {
        let data_dir = data_root.join("data");
        let runtime_dir = data_dir.join("runtime");
        let runtime_config_path = runtime_dir.join("config.yaml");
        Self {
            data_dir,
            runtime_dir,
            runtime_config_path,
            sidecar_path,
            privileged_launcher,
            inner: Arc::new(Mutex::new(CoreInner {
                child: None,
                status: CoreStatus::Stopped,
                child_kind: None,
                controller_port: None,
                restart_count: 0,
                last_error: None,
                generation: 0,
                active_controller: None,
                last_start_failure: None,
            })),
            operation_lock: Arc::new(Mutex::new(())),
            closing: Arc::new(AtomicBool::new(false)),
            state_events: broadcast::channel(16).0,
            resource_events: broadcast::channel(16).0,
            controller_stream_events: broadcast::channel(64).0,
            controller_stream_shutdown: broadcast::channel(16).0,
            event_ledger: Arc::new(StdMutex::new(None)),
            app_handle,
            #[cfg(test)]
            operation_pause: Arc::new(Mutex::new(None)),
            #[cfg(test)]
            restart_validation_pause: Arc::new(Mutex::new(None)),
            #[cfg(test)]
            delayed_rollback_pause: Arc::new(Mutex::new(None)),
            #[cfg(test)]
            skip_health_check: Arc::new(AtomicBool::new(false)),
            #[cfg(test)]
            delay_health_commit: Arc::new(AtomicBool::new(false)),
            #[cfg(test)]
            forced_health_failures: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub(crate) fn begin_shutdown(&self) {
        self.closing.store(true, Ordering::SeqCst);
    }

    pub(crate) fn is_closing(&self) -> bool {
        self.closing.load(Ordering::SeqCst)
    }

    #[cfg(all(test, unix))]
    pub fn runtime_config_path(&self) -> PathBuf {
        self.runtime_config_path.clone()
    }

    async fn raw_snapshot(&self) -> CoreSnapshot {
        let inner = self.inner.lock().await;
        self.snapshot_locked(&inner)
    }

    pub(crate) async fn snapshot(&self) -> Result<CoreSnapshot, String> {
        let mut inner = self.inner.lock().await;
        let transitioned = refresh_unexpected_exit(&mut inner)?;
        let snapshot = self.snapshot_locked(&inner);
        drop(inner);
        if transitioned {
            self.publish_state_change(snapshot.clone());
        }
        Ok(snapshot)
    }

    pub(crate) async fn active_controller(&self) -> Result<ActiveController, String> {
        if self.is_closing() {
            return Err("application is shutting down".into());
        }
        let mut inner = self.inner.lock().await;
        let transitioned = refresh_unexpected_exit(&mut inner)?;
        let snapshot = self.snapshot_locked(&inner);
        let controller = if inner.status == CoreStatus::Running {
            inner.active_controller.clone()
        } else {
            None
        };
        drop(inner);
        if transitioned {
            self.publish_state_change(snapshot.clone());
        }
        controller.ok_or_else(|| {
            format!(
                "Mihomo core is not running (current status: {:?})",
                snapshot.status
            )
        })
    }

    pub(crate) async fn is_controller_generation_active(&self, generation: u64) -> bool {
        let inner = self.inner.lock().await;
        inner.status == CoreStatus::Running
            && inner
                .active_controller
                .as_ref()
                .is_some_and(|controller| controller.generation == generation)
    }

    pub(crate) fn start_controller_streams(&self, controller: ActiveController) {
        // A new healthy generation supersedes every stream task from the previous core.
        let _ = self.controller_stream_shutdown.send(());
        crate::controller_streams::start_controller_streams(
            self.clone(),
            controller,
            self.controller_stream_shutdown.subscribe(),
        );
    }

    fn cancel_controller_streams(&self) {
        let _ = self.controller_stream_shutdown.send(());
    }

    fn clear_controller_streams(&self) {
        for event in [
            "mihomo://traffic",
            "mihomo://memory",
            "mihomo://logs",
            "mihomo://connections",
        ] {
            self.emit_controller_stream_event(event, Value::Null);
        }
    }

    pub(crate) fn emit_controller_stream_event(&self, event: &'static str, payload: Value) {
        let stream_event = ControllerStreamEvent {
            event,
            payload: payload.clone(),
        };
        let _ = self.controller_stream_events.send(stream_event);
        let Some(app) = &self.app_handle else {
            return;
        };
        if let Err(error) = app.emit(event, payload) {
            log::warn!("failed to emit Mihomo controller stream {event}: {error}");
        }
    }

    pub(crate) fn runtime_config(&self) -> Result<Value, String> {
        let contents = fs::read_to_string(&self.runtime_config_path).map_err(|error| {
            format!(
                "failed to read Mihomo runtime configuration {}: {error}",
                self.runtime_config_path.display()
            )
        })?;
        let config: Value = serde_yaml::from_str(&contents).map_err(|error| {
            format!(
                "failed to parse Mihomo runtime configuration {}: {error}",
                self.runtime_config_path.display()
            )
        })?;
        if !config.is_object() {
            return Err("Mihomo runtime configuration must be an object".into());
        }
        Ok(config)
    }

    #[cfg(all(test, unix))]
    async fn start(&self, config_state: &ConfigState) -> Result<(), String> {
        if self.is_running().await? {
            return Ok(());
        }
        let config = match config_state.controlled_mihomo_config() {
            Ok(config) => config,
            Err(error) => return self.fail_config_read(error).await,
        };
        self.start_with_config(config).await
    }

    #[cfg(all(test, unix))]
    async fn fail_config_read(&self, error: String) -> Result<(), String> {
        let mut inner = self.inner.lock().await;
        if inner.status != CoreStatus::Running {
            fail_start(&mut inner, error.clone());
        }
        Err(error)
    }

    async fn start_with_config(&self, config: Value) -> Result<(), String> {
        self.start_with_config_validation(config, true).await
    }

    async fn start_with_prevalidated_config(&self, config: Value) -> Result<(), String> {
        self.start_with_config_validation(config, false).await
    }

    async fn start_with_config_validation(
        &self,
        config: Value,
        validate_candidate: bool,
    ) -> Result<(), String> {
        let generation = {
            let mut inner = self.inner.lock().await;
            if refresh_unexpected_exit(&mut inner)? {
                self.publish_state_change(self.snapshot_locked(&inner));
            }
            if inner.child.is_some() && inner.status == CoreStatus::Running {
                return Ok(());
            }
            if inner.restart_count >= MAX_UNEXPECTED_RESTARTS {
                inner.status = CoreStatus::Failed;
                inner.last_error = Some("Mihomo restart limit reached".into());
                return Err("Mihomo restart limit reached; stop it before starting again".into());
            }
            inner.status = CoreStatus::Starting;
            inner.active_controller = None;
            inner.last_error = None;
            inner.last_start_failure = None;
            inner.generation = inner.generation.wrapping_add(1);
            inner.generation
        };

        let privileged = requires_privileged_lease(&config);
        #[cfg(windows)]
        let secure_controller = {
            let elevated = crate::windows::tun::elevated();
            if tun_enabled(&config) && !elevated {
                return self
                    .fail_attempt(
                        generation,
                        "Windows TUN requires administrator rights".into(),
                    )
                    .await;
            }
            elevated || config.get(crate::windows::service::BRIDGE).is_some()
        };
        #[cfg(not(windows))]
        let secure_controller = privileged;
        let configured_controller_secret = if secure_controller {
            None
        } else {
            match controller_secret_from_config(&config) {
                Ok(secret) => secret,
                Err(error) => return self.fail_attempt(generation, error).await,
            }
        };

        let mut last_error = None;
        let mut attempted_ports = std::collections::HashSet::new();
        for _ in 0..START_ATTEMPTS {
            // A failed privileged attempt may have disclosed its controller capability.
            // Never carry that capability into a replacement root process.
            let controller_secret = if secure_controller {
                match generation_secret() {
                    Ok(secret) => Some(secret),
                    Err(error) => return self.fail_attempt(generation, error).await,
                }
            } else {
                configured_controller_secret.clone()
            };
            let port = match allocate_distinct_loopback_port(&attempted_ports) {
                Ok(port) => port,
                Err(error) => return self.fail_attempt(generation, error).await,
            };
            attempted_ports.insert(port);
            // Start from a validated candidate. The canonical runtime belongs to the last
            // known-good core and is only replaced after this child is healthy.
            let staged = match self
                .stage_runtime_config_for_controller_with_validation(
                    config.clone(),
                    &format!("127.0.0.1:{port}"),
                    validate_candidate,
                )
                .await
            {
                Ok(staged) => staged,
                Err(error) => return self.fail_attempt(generation, error).await,
            };

            let (child, child_kind) = match self
                .spawn_attempt(&staged, privileged, controller_secret.as_deref())
                .await
            {
                Ok(child) => child,
                Err(error) => {
                    self.record_start_failure(generation, error.lease_failure, false)
                        .await;
                    self.discard_staged_runtime_config(&staged);
                    let retry = privileged && error.is_endpoint_unavailable();
                    let error = error.to_string();
                    if retry {
                        last_error = Some(error);
                        continue;
                    }
                    return self.fail_attempt(generation, error).await;
                }
            };
            self.clear_start_failure(generation).await;

            match self
                .attach_attempt_child(generation, child, child_kind, port)
                .await
            {
                Ok(true) => {}
                Ok(false) => {
                    self.discard_staged_runtime_config(&staged);
                    return Err(
                        "Mihomo start was cancelled before the child could be attached".into(),
                    );
                }
                Err(cleanup_error) => {
                    self.discard_staged_runtime_config(&staged);
                    return self
                        .fail_cleanup_uncertain(format!(
                            "Mihomo start was cancelled and privileged cleanup failed: {cleanup_error}"
                        ))
                        .await;
                }
            }
            let health = {
                #[cfg(test)]
                if consume_failure(&self.forced_health_failures) {
                    Err("forced Mihomo health failure".into())
                } else if self.skip_health_check.load(Ordering::Relaxed) {
                    Ok(())
                } else {
                    wait_for_health(port, controller_secret.as_deref()).await
                }
                #[cfg(not(test))]
                wait_for_health(port, controller_secret.as_deref()).await
            };
            match health {
                Ok(()) => {
                    #[cfg(windows)]
                    if tun_enabled(&config) {
                        if let Err(error) =
                            crate::windows::tun::verify(port, controller_secret.as_deref()).await
                        {
                            self.discard_staged_runtime_config(&staged);
                            return self.fail_attempt(generation, error).await;
                        }
                    }
                    #[cfg(windows)]
                    if let Some(port) = config
                        .get("mixed-port")
                        .and_then(Value::as_u64)
                        .and_then(|p| u16::try_from(p).ok())
                        .filter(|p| *p != 0)
                    {
                        if let Err(error) = self.check_mixed_port(port).await {
                            self.discard_staged_runtime_config(&staged);
                            return self.fail_attempt(generation, error).await;
                        }
                    }
                    #[cfg(windows)]
                    if config.get(crate::windows::service::BRIDGE).is_some() {
                        let pid = self.inner.lock().await.child.as_ref().and_then(Child::id);
                        let result = match pid {
                            Some(pid) => crate::windows::service::start(&config, pid).await,
                            None => Err("User Mihomo exited before service startup".into()),
                        };
                        if let Err(error) = result {
                            self.discard_staged_runtime_config(&staged);
                            return self.fail_attempt(generation, error).await;
                        }
                    }
                    #[cfg(test)]
                    if self.delay_health_commit.load(Ordering::Relaxed) {
                        sleep(Duration::from_millis(50)).await;
                    }
                    if !self.attempt_is_still_starting(generation).await {
                        self.discard_staged_runtime_config(&staged);
                        return Err(
                            "Mihomo start was cancelled before completing the health check".into(),
                        );
                    }
                    let previous_runtime = match fs::read(&self.runtime_config_path) {
                        Ok(contents) => Some(contents),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                        Err(error) => {
                            self.discard_staged_runtime_config(&staged);
                            return self
                                .fail_attempt(
                                    generation,
                                    format!(
                                        "failed to back up active Mihomo runtime configuration {}: {error}",
                                        self.runtime_config_path.display()
                                    ),
                                )
                                .await;
                        }
                    };
                    if let Err(error) = self.activate_staged_runtime_config(staged) {
                        return self.fail_attempt(generation, error).await;
                    }
                    match self
                        .mark_attempt_running(generation, &controller_secret)
                        .await
                    {
                        Ok(true) => {
                            let controller = self.active_controller().await?;
                            self.start_controller_streams(controller);
                            self.start_exit_monitor(generation);
                            return Ok(());
                        }
                        Ok(false) => {
                            if let Err(error) = self.restore_runtime_config(previous_runtime) {
                                return self.fail_attempt(generation, error).await;
                            }
                        }
                        Err(error) => {
                            if let Err(rollback_error) =
                                self.restore_runtime_config(previous_runtime)
                            {
                                return self
                                    .fail_attempt(
                                        generation,
                                        format!(
                                            "{error}; additionally failed to restore the previous Mihomo runtime configuration: {rollback_error}"
                                        ),
                                    )
                                    .await;
                            }
                            return self.fail_attempt(generation, error).await;
                        }
                    }
                    if self.attempt_is_still_starting(generation).await {
                        last_error =
                            Some("Mihomo exited before completing the health check".into());
                        if let Err(cleanup_error) = self.discard_attempt_child(generation).await {
                            return self
                                .fail_attempt(
                                    generation,
                                    format!(
                                        "Mihomo exited before completing the health check; privileged cleanup failed: {cleanup_error}"
                                    ),
                                )
                                .await;
                        }
                    } else {
                        return Err(
                            "Mihomo start was cancelled before completing the health check".into(),
                        );
                    }
                }
                Err(error) => {
                    self.discard_staged_runtime_config(&staged);
                    if let Err(cleanup_error) = self.discard_attempt_child(generation).await {
                        return self
                            .fail_attempt(
                                generation,
                                format!("{error}; privileged cleanup failed: {cleanup_error}"),
                            )
                            .await;
                    }
                    last_error = Some(error);
                }
            }
        }

        self.fail_attempt(
            generation,
            last_error.unwrap_or_else(|| "Mihomo failed to become healthy".into()),
        )
        .await
    }

    async fn spawn_attempt(
        &self,
        staged: &StagedRuntimeConfig,
        privileged: bool,
        generation_secret: Option<&str>,
    ) -> Result<(Child, CoreChildKind), PrivilegedLaunchError> {
        if privileged {
            let launcher = self.privileged_launcher.as_ref().ok_or_else(|| {
                PrivilegedLaunchError::from(
                    "TUN is enabled but no privileged session launcher is available",
                )
            })?;
            let serialized = privileged_runtime_payload(
                &staged.path,
                generation_secret
                    .ok_or_else(|| "TUN generation secret is unavailable".to_string())?,
            )?;
            let child = launcher.spawn(serialized).await?;
            return Ok((child, CoreChildKind::PrivilegedLease));
        }

        let mut command = core_command(&self.sidecar_path);
        #[cfg(windows)]
        if let Some(secret) = generation_secret {
            command.env("CLASH_OVERRIDE_SECRET", secret);
        }
        let child = command
            .arg("-d")
            .arg(&self.data_dir)
            .arg("-f")
            .arg(&staged.path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| format!("failed to spawn packaged Mihomo sidecar: {error}"))?;
        #[cfg(windows)]
        crate::windows::track_core(&child)?;
        Ok((child, CoreChildKind::Direct))
    }
    async fn attach_attempt_child(
        &self,
        generation: u64,
        child: Child,
        kind: CoreChildKind,
        port: u16,
    ) -> Result<bool, String> {
        let mut inner = self.inner.lock().await;
        if inner.generation == generation && inner.status == CoreStatus::Starting {
            inner.child = Some(child);
            inner.child_kind = Some(kind);
            inner.controller_port = Some(port);
            Ok(true)
        } else {
            drop(inner);
            stop_owned_child(child, kind).await?;
            Ok(false)
        }
    }

    async fn discard_attempt_child(&self, generation: u64) -> Result<(), String> {
        let owned = {
            let mut inner = self.inner.lock().await;
            if inner.generation == generation {
                inner.child.take().zip(inner.child_kind.take())
            } else {
                None
            }
        };
        if let Some((child, kind)) = owned {
            if let Err(error) = stop_owned_child(child, kind).await {
                self.record_start_failure(generation, None, true).await;
                return Err(error);
            }
        }
        Ok(())
    }

    async fn record_start_failure(
        &self,
        generation: u64,
        lease_failure: Option<LeaseFailureKind>,
        cleanup_uncertain: bool,
    ) {
        let mut inner = self.inner.lock().await;
        if inner.generation != generation {
            return;
        }
        let failure = inner
            .last_start_failure
            .get_or_insert_with(CoreStartFailure::default);
        if lease_failure.is_some() {
            failure.lease_failure = lease_failure;
        }
        failure.cleanup_uncertain |= cleanup_uncertain;
    }

    async fn clear_start_failure(&self, generation: u64) {
        let mut inner = self.inner.lock().await;
        if inner.generation == generation {
            inner.last_start_failure = None;
        }
    }

    async fn mark_attempt_running(
        &self,
        generation: u64,
        secret: &Option<String>,
    ) -> Result<bool, String> {
        let mut inner = self.inner.lock().await;
        if inner.generation != generation || inner.status != CoreStatus::Starting {
            return Ok(false);
        }
        let Some(child) = inner.child.as_mut() else {
            return Ok(false);
        };
        if let Some(status) = child
            .try_wait()
            .map_err(|error| format!("failed to inspect Mihomo child: {error}"))?
        {
            inner.child = None;
            inner.controller_port = None;
            let child_kind = inner.child_kind.take();
            inner.last_start_failure = Some(CoreStartFailure {
                #[cfg(target_os = "macos")]
                lease_failure: child_kind
                    .filter(|kind| *kind == CoreChildKind::PrivilegedLease)
                    .and_then(|_| LeaseFailureKind::from_exit_status(&status)),
                #[cfg(windows)]
                lease_failure: None,
                cleanup_uncertain: false,
            });
            inner.active_controller = None;
            inner.last_error = Some(core_child_exit_error(
                child_kind,
                &status,
                "before health check",
            ));
            return Ok(false);
        }
        let port = inner
            .controller_port
            .ok_or_else(|| "Mihomo health check succeeded without a controller port".to_string())?;
        inner.status = CoreStatus::Running;
        inner.last_start_failure = None;
        inner.active_controller = Some(ActiveController {
            url: format!("http://127.0.0.1:{port}"),
            secret: secret.clone(),
            generation,
        });
        Ok(true)
    }

    async fn attempt_is_still_starting(&self, generation: u64) -> bool {
        let inner = self.inner.lock().await;
        inner.generation == generation && inner.status == CoreStatus::Starting
    }

    async fn fail_attempt(&self, generation: u64, error: String) -> Result<(), String> {
        let error = match self.discard_attempt_child(generation).await {
            Ok(()) => error,
            Err(cleanup_error) => {
                format!("{error}; privileged cleanup failed: {cleanup_error}")
            }
        };
        let mut inner = self.inner.lock().await;
        if inner.generation == generation {
            fail_start(&mut inner, error.clone());
        }
        Err(error)
    }

    async fn fail_cleanup_uncertain(&self, error: String) -> Result<(), String> {
        let mut inner = self.inner.lock().await;
        let failure = inner
            .last_start_failure
            .get_or_insert_with(CoreStartFailure::default);
        failure.cleanup_uncertain = true;
        fail_start(&mut inner, error.clone());
        Err(error)
    }

    async fn stop(&self) -> Result<(), String> {
        self.stop_with_restart_reset(true).await
    }

    async fn stop_with_restart_reset(&self, reset_restart_count: bool) -> Result<(), String> {
        #[cfg(windows)]
        if let Ok(config) = self.runtime_config() {
            let controller = self.inner.lock().await.active_controller.clone();
            if let Some(controller) = controller {
                if config.get(crate::windows::service::BRIDGE).is_some() {
                    crate::windows::service::stop().await;
                } else if tun_enabled(&config) {
                    crate::windows::tun::close_adapter(&controller).await;
                }
            }
        }
        let (owned, stopping) = {
            let mut inner = self.inner.lock().await;
            inner.generation = inner.generation.wrapping_add(1);
            inner.status = CoreStatus::Stopping;
            inner.controller_port = None;
            inner.active_controller = None;
            let owned = inner.child.take().zip(inner.child_kind.take());
            (owned, self.snapshot_locked(&inner))
        };
        self.publish_state_change(stopping);
        self.cancel_controller_streams();
        if let Some((child, kind)) = owned {
            if let Err(error) = stop_owned_child(child, kind).await {
                let failed = {
                    let mut inner = self.inner.lock().await;
                    inner.status = CoreStatus::Failed;
                    inner.controller_port = None;
                    inner.active_controller = None;
                    inner.last_error = Some(error.clone());
                    self.snapshot_locked(&inner)
                };
                self.cancel_controller_streams();
                self.publish_state_change(failed);
                return Err(error);
            }
        }
        let stopped = {
            let mut inner = self.inner.lock().await;
            inner.status = CoreStatus::Stopped;
            inner.controller_port = None;
            inner.active_controller = None;
            if reset_restart_count {
                inner.restart_count = 0;
            }
            inner.last_error = None;
            self.snapshot_locked(&inner)
        };
        self.cancel_controller_streams();
        self.publish_state_change(stopped);
        Ok(())
    }

    async fn get_operation(&self) -> Result<CoreSnapshot, String> {
        let _operation = self.operation_lock.lock().await;
        self.pause_operation_if_hooked().await;
        let before = self.raw_snapshot().await;
        emit_if_changed(self, &before).await
    }

    #[cfg(all(test, unix))]
    async fn start_operation(&self, config_state: &ConfigState) -> Result<CoreSnapshot, String> {
        let _operation = self.operation_lock.lock().await;
        self.pause_operation_if_hooked().await;
        let before = command_snapshot(self).await?;
        let result = self.start(config_state).await;
        let after = emit_if_changed(self, &before).await?;
        if result.is_ok() && before.status != CoreStatus::Running {
            self.publish_resource_event(true);
        }
        result.map(|()| after)
    }

    pub(crate) async fn start_operation_with_runtime_config(
        &self,
        config: Value,
    ) -> Result<CoreSnapshot, String> {
        if self.is_closing() {
            return Err("application is shutting down".into());
        }
        let _operation = self.operation_lock.lock().await;
        if self.is_closing() {
            return Err("application is shutting down".into());
        }
        self.pause_operation_if_hooked().await;
        let before = command_snapshot(self).await?;
        let result = self.start_with_config(config).await;
        let after = emit_if_changed(self, &before).await?;
        if result.is_ok() && before.status != CoreStatus::Running {
            self.publish_resource_event(true);
        }
        result.map(|()| after)
    }

    pub(crate) async fn ensure_operation_with_runtime_config(
        &self,
        config: Value,
    ) -> Result<CoreSnapshot, String> {
        if self.is_closing() {
            return Err("application is shutting down".into());
        }
        let _operation = self.operation_lock.lock().await;
        if self.is_closing() {
            return Err("application is shutting down".into());
        }
        self.pause_operation_if_hooked().await;
        let before = command_snapshot(self).await?;
        let expected_kind = if requires_privileged_lease(&config) {
            CoreChildKind::PrivilegedLease
        } else {
            CoreChildKind::Direct
        };
        let current_kind = self.inner.lock().await.child_kind;

        if before.status == CoreStatus::Running && current_kind == Some(expected_kind) {
            return Ok(before);
        }

        if before.status == CoreStatus::Running {
            self.pause_restart_validation_if_hooked().await;
            let validated = self.prevalidate_runtime_config(config).await?;
            return self
                .restart_operation_with_prevalidated_runtime_config_locked(validated)
                .await
                .map_err(RestartLockedError::into_message);
        }

        let result = self.start_with_config(config).await;
        let after = emit_if_changed(self, &before).await?;
        if result.is_ok() {
            self.publish_resource_event(true);
        }
        result.map(|()| after)
    }

    async fn stop_operation(&self) -> Result<CoreSnapshot, String> {
        let _operation = self.operation_lock.lock().await;
        self.pause_operation_if_hooked().await;
        let before = command_snapshot(self).await?;
        let result = self.stop().await;
        let after = emit_if_changed(self, &before).await?;
        result.map(|()| after)
    }

    pub(crate) async fn shutdown_operation(&self) -> Result<CoreSnapshot, String> {
        self.stop_operation().await
    }

    pub(crate) async fn restart_operation_with_runtime_config(
        &self,
        config: Value,
    ) -> Result<CoreSnapshot, String> {
        if self.is_closing() {
            return Err("application is shutting down".into());
        }
        let _operation = self.operation_lock.lock().await;
        if self.is_closing() {
            return Err("application is shutting down".into());
        }
        self.pause_operation_if_hooked().await;
        self.pause_restart_validation_if_hooked().await;
        // Keep validation and the following stop/start in one lifecycle operation. A stop
        // queued while validation is in progress therefore remains the final operation.
        let validated = self.prevalidate_runtime_config(config).await?;
        self.restart_operation_with_prevalidated_runtime_config_locked(validated)
            .await
            .map_err(RestartLockedError::into_message)
    }

    async fn restart_operation_with_prevalidated_runtime_config_locked(
        &self,
        validated: ValidatedRuntimeConfig,
    ) -> Result<CoreSnapshot, RestartLockedError> {
        let before = command_snapshot(self)
            .await
            .map_err(RestartLockedError::Stop)?;
        let stop_result = self.stop_with_restart_reset(false).await;
        if let Err(error) = stop_result {
            emit_if_changed(self, &before)
                .await
                .map_err(RestartLockedError::Stop)?;
            return Err(RestartLockedError::Stop(error));
        }
        self.clear_controller_streams();
        let result = self.start_with_prevalidated_config(validated.config).await;
        let after = match self.snapshot().await {
            Ok(snapshot) => snapshot,
            Err(error) => return Err(self.classify_restart_start_error(error).await),
        };
        self.publish_state_change(after.clone());
        if result.is_ok() {
            self.publish_resource_event(true);
        }
        match result {
            Ok(()) => Ok(after),
            Err(error) => Err(self.classify_restart_start_error(error).await),
        }
    }

    async fn classify_restart_start_error(&self, message: String) -> RestartLockedError {
        let failure = self
            .inner
            .lock()
            .await
            .last_start_failure
            .unwrap_or_default();
        RestartLockedError::Start {
            message,
            lease_failure: failure.lease_failure,
            cleanup_uncertain: failure.cleanup_uncertain,
        }
    }

    #[allow(dead_code)] // Wired into the TUN command transaction in the next Task 3 slice.
    pub(crate) async fn begin_delayed_restart_transaction(
        &self,
        candidate_runtime: Value,
        previous_runtime: Value,
    ) -> Result<DelayedRestartTransaction, DelayedRestartBeginError> {
        let operation_guard = self.operation_lock.clone().lock_owned().await;
        self.pause_operation_if_hooked().await;
        self.begin_delayed_restart_transaction_locked(
            candidate_runtime,
            previous_runtime,
            operation_guard,
        )
        .await
    }

    async fn begin_delayed_restart_transaction_locked(
        &self,
        candidate_runtime: Value,
        previous_runtime: Value,
        operation_guard: OwnedMutexGuard<()>,
    ) -> Result<DelayedRestartTransaction, DelayedRestartBeginError> {
        let before = self
            .snapshot()
            .await
            .map_err(DelayedRestartBeginError::restored)?;
        let previous_mode = {
            let inner = self.inner.lock().await;
            match before.status {
                CoreStatus::Running => match inner.child_kind {
                    Some(kind) => PreviousCoreMode::Running(kind),
                    None => {
                        return Err(DelayedRestartBeginError::restored(
                            "running Mihomo core has no owned child mode",
                        ))
                    }
                },
                CoreStatus::Stopped if inner.child.is_none() && inner.child_kind.is_none() => {
                    PreviousCoreMode::Stopped
                }
                status => {
                    return Err(DelayedRestartBeginError::restored(format!(
                        "delayed Mihomo restart requires a stable running or stopped core (current status: {status:?})"
                    )))
                }
            }
        };

        let candidate = self
            .prevalidate_runtime_config(candidate_runtime)
            .await
            .map_err(DelayedRestartBeginError::restored)?;
        let previous = self
            .prevalidate_runtime_config(previous_runtime)
            .await
            .map_err(DelayedRestartBeginError::restored)?;

        if let PreviousCoreMode::Running(kind) = previous_mode {
            let expected_kind = if requires_privileged_lease(&previous.config) {
                CoreChildKind::PrivilegedLease
            } else {
                CoreChildKind::Direct
            };
            if kind != expected_kind {
                return Err(DelayedRestartBeginError::restored(
                    "provided previous runtime does not match the effective Mihomo child mode",
                ));
            }
            match self
                .restart_operation_with_prevalidated_runtime_config_locked(candidate)
                .await
            {
                Ok(_) => {
                    return Ok(DelayedRestartTransaction {
                        previous_runtime: previous,
                        previous_mode,
                        stopped_runtime: None,
                        operation_guard,
                    })
                }
                Err(RestartLockedError::Stop(error)) => {
                    return Err(DelayedRestartBeginError::uncertain(format!(
                        "candidate runtime was not started because the previous Mihomo core could not be stopped cleanly: {error}"
                    ), None))
                }
                Err(RestartLockedError::Start {
                    message: candidate_error,
                    lease_failure,
                    cleanup_uncertain,
                }) => {
                    if cleanup_uncertain {
                        return Err(DelayedRestartBeginError::uncertain(
                            format!(
                                "candidate Mihomo runtime failed and privileged cleanup was not confirmed; the previous runtime was not restarted: {candidate_error}"
                            ),
                            lease_failure,
                        ));
                    }
                    let restore = self
                        .restart_operation_with_prevalidated_runtime_config_locked(previous)
                        .await;
                    return match restore {
                        Ok(_) => Err(DelayedRestartBeginError::Restored {
                            message: format!(
                                "candidate Mihomo runtime failed to start and the previous runtime was restored: {candidate_error}"
                            ),
                            lease_failure,
                        }),
                        Err(restore_error) => {
                            let restore_cause = restore_error.lease_failure();
                            Err(DelayedRestartBeginError::uncertain(
                                format!(
                                    "candidate Mihomo runtime failed to start: {candidate_error}; restoring the previous runtime also failed: {}",
                                    restore_error.into_message()
                                ),
                                lease_failure.or(restore_cause),
                            ))
                        }
                    };
                }
            }
        }

        let staged = self
            .stage_prevalidated_runtime_config(candidate.config)
            .await
            .map_err(DelayedRestartBeginError::restored)?;
        let stopped_runtime = self
            .begin_staged_runtime_config_transaction(staged)
            .map_err(DelayedRestartBeginError::restored)?;
        Ok(DelayedRestartTransaction {
            previous_runtime: previous,
            previous_mode,
            stopped_runtime: Some(stopped_runtime),
            operation_guard,
        })
    }

    #[allow(dead_code)] // Wired into the TUN command transaction in the next Task 3 slice.
    pub(crate) fn commit_delayed_restart_transaction(
        &self,
        transaction: DelayedRestartTransaction,
    ) {
        let DelayedRestartTransaction {
            stopped_runtime,
            operation_guard,
            ..
        } = transaction;
        if let Some(runtime) = stopped_runtime {
            self.commit_staged_runtime_config_transaction(runtime);
        }
        drop(operation_guard);
    }

    #[allow(dead_code)] // Wired into the TUN command transaction in the next Task 3 slice.
    pub(crate) async fn rollback_delayed_restart_transaction(
        &self,
        transaction: DelayedRestartTransaction,
    ) -> Result<CoreSnapshot, DelayedRestartRollbackError> {
        let rollback_state = self.clone();
        let inspection_state = self.clone();
        let (result_sender, result_receiver) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let result = rollback_state
                .rollback_delayed_restart_transaction_inner(transaction)
                .await;
            let _ = result_sender.send(result);
        });
        match result_receiver.await {
            Ok(result) => result,
            Err(error) => {
                let mut snapshot = inspection_state.raw_snapshot().await;
                let message = format!(
                    "delayed Mihomo rollback task did not complete; effective state is uncertain: {error}"
                );
                snapshot.last_error = Some(message.clone());
                Err(DelayedRestartRollbackError {
                    message,
                    uncertain: true,
                    lease_failure: None,
                    snapshot: Box::new(snapshot),
                })
            }
        }
    }

    async fn rollback_delayed_restart_transaction_inner(
        &self,
        transaction: DelayedRestartTransaction,
    ) -> Result<CoreSnapshot, DelayedRestartRollbackError> {
        #[cfg(test)]
        self.pause_delayed_rollback_if_hooked().await;
        let DelayedRestartTransaction {
            previous_runtime,
            previous_mode,
            stopped_runtime,
            operation_guard,
        } = transaction;
        let result = match previous_mode {
            PreviousCoreMode::Running(expected_kind) => {
                match self
                    .restart_operation_with_prevalidated_runtime_config_locked(previous_runtime)
                    .await
                {
                    Ok(snapshot) => {
                        let restored_kind = self.inner.lock().await.child_kind;
                        if restored_kind == Some(expected_kind) {
                            Ok(snapshot)
                        } else {
                            Err((
                                format!(
                                    "previous Mihomo runtime restarted with the wrong child mode: expected {expected_kind:?}, got {restored_kind:?}"
                                ),
                                None,
                            ))
                        }
                    }
                    Err(error) => {
                        let lease_failure = error.lease_failure();
                        Err((error.into_message(), lease_failure))
                    }
                }
            }
            PreviousCoreMode::Stopped => {
                let runtime = stopped_runtime.ok_or_else(|| {
                    "stopped delayed restart transaction lost its runtime rollback state"
                        .to_string()
                });
                match runtime
                    .and_then(|runtime| self.rollback_staged_runtime_config_transaction(runtime))
                {
                    Ok(()) => self.snapshot().await.map_err(|error| (error, None)),
                    Err(error) => Err((error, None)),
                }
            }
        };
        drop(operation_guard);
        match result {
            Ok(snapshot) => Ok(snapshot),
            Err((message, lease_failure)) => {
                let snapshot = match self.snapshot().await {
                    Ok(snapshot) => snapshot,
                    Err(snapshot_error) => {
                        let mut snapshot = self.raw_snapshot().await;
                        snapshot.last_error = Some(format!(
                            "{message}; additionally failed to inspect rollback state: {snapshot_error}"
                        ));
                        snapshot
                    }
                };
                Err(DelayedRestartRollbackError {
                    message: format!(
                        "failed to restore the previous Mihomo runtime; effective state is uncertain: {message}"
                    ),
                    uncertain: true,
                    lease_failure,
                    snapshot: Box::new(snapshot),
                })
            }
        }
    }

    async fn pause_operation_if_hooked(&self) {
        #[cfg(test)]
        if let Some(barrier) = self.operation_pause.lock().await.take() {
            barrier.wait().await;
        }
    }

    async fn pause_restart_validation_if_hooked(&self) {
        #[cfg(test)]
        if let Some(pause) = self.restart_validation_pause.lock().await.take() {
            pause.reached.wait().await;
            pause.resume.notified().await;
        }
    }

    #[cfg(test)]
    async fn pause_delayed_rollback_if_hooked(&self) {
        if let Some(pause) = self.delayed_rollback_pause.lock().await.take() {
            pause.reached.wait().await;
            pause.resume.notified().await;
        }
    }

    fn snapshot_locked(&self, inner: &CoreInner) -> CoreSnapshot {
        CoreSnapshot {
            status: inner.status,
            data_dir: self.data_dir.display().to_string(),
            runtime_dir: self.runtime_dir.display().to_string(),
            runtime_config_path: self.runtime_config_path.display().to_string(),
            restart_count: inner.restart_count,
            last_error: inner.last_error.clone(),
        }
    }

    fn start_exit_monitor(&self, generation: u64) {
        let state = self.clone();
        tokio::spawn(async move {
            state.monitor_unexpected_exit(generation).await;
        });
    }

    async fn monitor_unexpected_exit(&self, generation: u64) {
        #[cfg(windows)]
        let watch_service = self
            .runtime_config()
            .is_ok_and(|v| v.get(crate::windows::service::BRIDGE).is_some());
        #[cfg(windows)]
        let mut last_check = std::time::Instant::now();
        loop {
            sleep(Duration::from_millis(25)).await;
            #[cfg(windows)]
            let service_lost = if watch_service && last_check.elapsed() >= Duration::from_secs(2) {
                last_check = std::time::Instant::now();
                !crate::windows::service::running() || !crate::windows::tun::adapter_exists()
            } else {
                false
            };
            let transition = {
                let mut inner = self.inner.lock().await;
                if inner.generation != generation || inner.status != CoreStatus::Running {
                    return;
                }
                // Use normal crash recovery to drop the stale uplink binding and
                // emit the cleared TUN state if the service disappears first.
                #[cfg(windows)]
                if service_lost {
                    if let Some(child) = inner.child.as_mut() {
                        let _ = child.start_kill();
                    }
                }
                match refresh_unexpected_exit(&mut inner) {
                    Ok(true) => Some(self.snapshot_locked(&inner)),
                    Ok(false) => None,
                    Err(error) => {
                        fail_start(&mut inner, error);
                        Some(self.snapshot_locked(&inner))
                    }
                }
            };
            if let Some(snapshot) = transition {
                self.publish_state_change(snapshot);
                return;
            }
        }
    }

    fn publish_state_change(&self, snapshot: CoreSnapshot) {
        let mut last_published = match self.event_ledger.lock() {
            Ok(last_published) => last_published,
            Err(_) => {
                log::warn!("Mihomo event ledger lock was poisoned");
                return;
            }
        };
        if last_published.as_ref() == Some(&snapshot) {
            return;
        }
        *last_published = Some(snapshot.clone());
        drop(last_published);
        let _ = self.state_events.send(snapshot.clone());
        if let Some(app) = &self.app_handle {
            match snapshot.status {
                // The first healthy generation may arrive via webview recovery or a manual start.
                CoreStatus::Running => app
                    .state::<crate::sys::SystemProxyState>()
                    .start_restore_task(app.clone()),
                CoreStatus::RestartPending | CoreStatus::Failed => {
                    let app = app.clone();
                    tauri::async_runtime::spawn(async move { recover_after_exit(app).await });
                }
                _ => {}
            }
            if let Err(error) = app.emit("mihomo://state-changed", snapshot.clone()) {
                log::warn!("failed to emit Mihomo state change from monitor: {error}");
            }
        }
        if snapshot.status != CoreStatus::Running {
            self.cancel_controller_streams();
            self.clear_controller_streams();
            self.publish_resource_event(false);
        }
    }

    fn publish_resource_event(&self, ready: bool) {
        let _ = self.resource_events.send(ready);
        let Some(app) = &self.app_handle else {
            return;
        };
        let payload = if ready {
            Value::Bool(true)
        } else {
            Value::Null
        };
        for event in ["mihomo://groups-changed", "mihomo://rules-changed"] {
            if let Err(error) = app.emit(event, payload.clone()) {
                log::warn!("failed to emit Mihomo resource event {event}: {error}");
            }
        }
    }

    pub(crate) fn emit_controller_resource_invalidation(&self, event: &'static str) {
        let Some(app) = &self.app_handle else {
            return;
        };
        if let Err(error) = app.emit(event, Value::Bool(true)) {
            log::warn!("failed to emit Mihomo controller resource event {event}: {error}");
        }
    }

    pub(crate) async fn stage_runtime_config(
        &self,
        config: Value,
    ) -> Result<StagedRuntimeConfig, String> {
        let active_controller = {
            let inner = self.inner.lock().await;
            inner
                .active_controller
                .as_ref()
                .map(|controller| controller.url.trim_start_matches("http://").to_string())
        };
        let controller = match active_controller {
            Some(controller) => controller,
            None => format!("127.0.0.1:{}", allocate_loopback_port()?),
        };
        self.stage_runtime_config_for_controller(config, &controller)
            .await
    }

    async fn prevalidate_runtime_config(
        &self,
        config: Value,
    ) -> Result<ValidatedRuntimeConfig, String> {
        let staged = self.stage_runtime_config(config.clone()).await?;
        self.discard_staged_runtime_config(&staged);
        Ok(ValidatedRuntimeConfig { config })
    }

    async fn stage_prevalidated_runtime_config(
        &self,
        config: Value,
    ) -> Result<StagedRuntimeConfig, String> {
        let active_controller = {
            let inner = self.inner.lock().await;
            inner
                .active_controller
                .as_ref()
                .map(|controller| controller.url.trim_start_matches("http://").to_string())
        };
        let controller = match active_controller {
            Some(controller) => controller,
            None => format!("127.0.0.1:{}", allocate_loopback_port()?),
        };
        self.stage_runtime_config_for_controller_with_validation(config, &controller, false)
            .await
    }

    async fn stage_runtime_config_for_controller(
        &self,
        config: Value,
        controller: &str,
    ) -> Result<StagedRuntimeConfig, String> {
        self.stage_runtime_config_for_controller_with_validation(config, controller, true)
            .await
    }

    async fn stage_runtime_config_for_controller_with_validation(
        &self,
        config: Value,
        controller: &str,
        validate_candidate: bool,
    ) -> Result<StagedRuntimeConfig, String> {
        let path = self.runtime_dir.join(format!(
            ".profile-candidate.{}.{}.yaml",
            std::process::id(),
            RUNTIME_CANDIDATE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        write_runtime_config_to(&path, config, controller)?;
        if validate_candidate {
            if let Err(error) = validate_core_config(&self.sidecar_path, &path).await {
                let _ = fs::remove_file(&path);
                return Err(error);
            }
        }
        Ok(StagedRuntimeConfig { path })
    }

    pub(crate) fn activate_staged_runtime_config(
        &self,
        staged: StagedRuntimeConfig,
    ) -> Result<(), String> {
        fs::rename(&staged.path, &self.runtime_config_path).map_err(|error| {
            let _ = fs::remove_file(&staged.path);
            format!(
                "failed to activate runtime configuration {}: {error}",
                self.runtime_config_path.display()
            )
        })
    }

    pub(crate) fn begin_staged_runtime_config_transaction(
        &self,
        staged: StagedRuntimeConfig,
    ) -> Result<RuntimeConfigTransaction, String> {
        let previous_runtime = match fs::read(&self.runtime_config_path) {
            Ok(contents) => Some(contents),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                self.discard_staged_runtime_config(&staged);
                return Err(format!(
                    "failed to back up active Mihomo runtime configuration {}: {error}",
                    self.runtime_config_path.display()
                ));
            }
        };
        let backup_path = previous_runtime.as_ref().map(|contents| {
            let path = self.runtime_dir.join(format!(
                ".profile-rollback.{}.{}.yaml",
                std::process::id(),
                RUNTIME_CANDIDATE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            (path, contents)
        });
        let backup_path = match backup_path {
            Some((path, contents)) => {
                if let Err(error) = write_atomically(&path, contents) {
                    self.discard_staged_runtime_config(&staged);
                    return Err(format!(
                        "failed to back up active Mihomo runtime configuration: {error}"
                    ));
                }
                Some(path)
            }
            None => None,
        };
        if let Err(error) = self.activate_staged_runtime_config(staged) {
            if let Some(path) = &backup_path {
                let _ = fs::remove_file(path);
            }
            return Err(error);
        }
        Ok(RuntimeConfigTransaction {
            previous_runtime,
            backup_path,
        })
    }

    pub(crate) fn commit_staged_runtime_config_transaction(
        &self,
        transaction: RuntimeConfigTransaction,
    ) {
        if let Some(path) = transaction.backup_path {
            let _ = fs::remove_file(path);
        }
    }

    pub(crate) fn rollback_staged_runtime_config_transaction(
        &self,
        transaction: RuntimeConfigTransaction,
    ) -> Result<(), String> {
        let result = self.restore_runtime_config(transaction.previous_runtime);
        if let Some(path) = transaction.backup_path {
            let _ = fs::remove_file(path);
        }
        result
    }

    fn restore_runtime_config(&self, previous_runtime: Option<Vec<u8>>) -> Result<(), String> {
        match previous_runtime {
            Some(contents) => {
                write_atomically(&self.runtime_config_path, &contents).map_err(|error| {
                    format!("failed to restore the previous Mihomo runtime configuration: {error}")
                })
            }
            None => match fs::remove_file(&self.runtime_config_path) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(format!(
                    "failed to remove unpublished Mihomo runtime configuration {}: {error}",
                    self.runtime_config_path.display()
                )),
            },
        }
    }

    pub(crate) fn discard_staged_runtime_config(&self, staged: &StagedRuntimeConfig) {
        let _ = fs::remove_file(&staged.path);
    }

    pub(crate) async fn is_running(&self) -> Result<bool, String> {
        Ok(self.snapshot().await?.status == CoreStatus::Running)
    }

    #[cfg(windows)]
    pub(crate) async fn check_mixed_port(&self, port: u16) -> Result<(), String> {
        let pid = self
            .inner
            .lock()
            .await
            .child
            .as_ref()
            .and_then(Child::id)
            .ok_or("Mihomo is no longer running")?;
        crate::windows::check_listener(pid, port).await
    }

    #[cfg(target_os = "macos")]
    pub(crate) async fn tun_effective_enabled(&self) -> Result<bool, String> {
        let mut inner = self.inner.lock().await;
        let transitioned = refresh_unexpected_exit(&mut inner)?;
        let snapshot = self.snapshot_locked(&inner);
        let effective = inner.status == CoreStatus::Running
            && inner.child_kind == Some(CoreChildKind::PrivilegedLease);
        drop(inner);
        if transitioned {
            self.publish_state_change(snapshot);
        }
        Ok(effective)
    }

    #[cfg(target_os = "macos")]
    pub(crate) async fn last_lease_failure(&self) -> Option<LeaseFailureKind> {
        self.inner
            .lock()
            .await
            .last_start_failure
            .and_then(|failure| failure.lease_failure)
    }

    pub(crate) async fn transaction_snapshot(&self) -> Result<CoreSnapshot, String> {
        self.snapshot().await
    }

    pub(crate) async fn begin_apply_runtime_transaction(
        &self,
        candidate_runtime: Value,
        previous_runtime: Value,
    ) -> Result<ApplyRuntimeTransaction, ApplyRuntimeBeginError> {
        let operation_guard = self.operation_lock.clone().lock_owned().await;
        self.pause_operation_if_hooked().await;
        let candidate_kind = if requires_privileged_lease(&candidate_runtime) {
            CoreChildKind::PrivilegedLease
        } else {
            CoreChildKind::Direct
        };
        let current_mode = {
            let snapshot = self
                .snapshot()
                .await
                .map_err(ApplyRuntimeBeginError::restored)?;
            let inner = self.inner.lock().await;
            match snapshot.status {
                CoreStatus::Running => match inner.child_kind {
                    Some(kind) => PreviousCoreMode::Running(kind),
                    None => {
                        return Err(ApplyRuntimeBeginError::restored(
                            "running Mihomo core has no owned child mode",
                        ));
                    }
                },
                CoreStatus::Stopped if inner.child.is_none() && inner.child_kind.is_none() => {
                    PreviousCoreMode::Stopped
                }
                status => {
                    return Err(ApplyRuntimeBeginError::restored(format!(
                        "applying Mihomo runtime settings requires a stable running or stopped core (current status: {status:?})"
                    )));
                }
            }
        };

        if current_mode == PreviousCoreMode::Running(candidate_kind) {
            let staged = self
                .stage_runtime_config(candidate_runtime)
                .await
                .map_err(ApplyRuntimeBeginError::restored)?;
            return self
                .begin_hot_reload_staged_runtime_config_locked(staged, operation_guard)
                .await
                .map(ApplyRuntimeTransaction::HotReload)
                .map_err(|error| match error {
                    HotReloadBeginError::Restored(message) => {
                        ApplyRuntimeBeginError::restored(message)
                    }
                    HotReloadBeginError::Uncertain(message) => ApplyRuntimeBeginError::Uncertain {
                        message,
                        lease_failure: None,
                    },
                });
        }

        self.begin_delayed_restart_transaction_locked(
            candidate_runtime,
            previous_runtime,
            operation_guard,
        )
        .await
        .map(ApplyRuntimeTransaction::DelayedRestart)
        .map_err(Into::into)
    }

    pub(crate) async fn commit_apply_runtime_transaction(
        &self,
        transaction: ApplyRuntimeTransaction,
    ) {
        match transaction {
            ApplyRuntimeTransaction::HotReload(transaction) => {
                self.commit_hot_reload_transaction(transaction, false).await;
            }
            ApplyRuntimeTransaction::DelayedRestart(transaction) => {
                self.commit_delayed_restart_transaction(transaction);
            }
        }
    }

    pub(crate) async fn rollback_apply_runtime_transaction(
        &self,
        transaction: ApplyRuntimeTransaction,
    ) -> Result<CoreSnapshot, ApplyRuntimeRollbackError> {
        let rollback_state = self.clone();
        let inspection_state = self.clone();
        let (result_sender, result_receiver) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let result = match transaction {
                ApplyRuntimeTransaction::HotReload(transaction) => {
                    match rollback_state
                        .rollback_hot_reload_transaction_inner(transaction)
                        .await
                    {
                        Ok(()) => Ok(rollback_state.raw_snapshot().await),
                        Err(message) => Err(DelayedRestartRollbackError {
                            message,
                            uncertain: true,
                            lease_failure: None,
                            snapshot: Box::new(rollback_state.raw_snapshot().await),
                        }),
                    }
                }
                ApplyRuntimeTransaction::DelayedRestart(transaction) => {
                    let result = rollback_state
                        .rollback_delayed_restart_transaction_inner(transaction)
                        .await;
                    let _ = result_sender.send(result);
                    return;
                }
            };
            let _ = result_sender.send(result);
        });
        match result_receiver.await {
            Ok(result) => result,
            Err(error) => {
                let mut snapshot = inspection_state.raw_snapshot().await;
                let message = format!(
                    "Mihomo apply rollback task did not complete; effective state is uncertain: {error}"
                );
                snapshot.last_error = Some(message.clone());
                Err(DelayedRestartRollbackError {
                    message,
                    uncertain: true,
                    lease_failure: None,
                    snapshot: Box::new(snapshot),
                })
            }
        }
    }

    pub(crate) async fn begin_hot_reload_staged_runtime_config(
        &self,
        staged: StagedRuntimeConfig,
    ) -> Result<HotReloadTransaction, HotReloadBeginError> {
        let operation_guard = self.operation_lock.clone().lock_owned().await;
        self.begin_hot_reload_staged_runtime_config_locked(staged, operation_guard)
            .await
    }

    async fn begin_hot_reload_staged_runtime_config_locked(
        &self,
        staged: StagedRuntimeConfig,
        operation_guard: OwnedMutexGuard<()>,
    ) -> Result<HotReloadTransaction, HotReloadBeginError> {
        let child_kind = {
            let inner = self.inner.lock().await;
            if inner.status != CoreStatus::Running {
                self.discard_staged_runtime_config(&staged);
                return Err(HotReloadBeginError::Restored(format!(
                    "Mihomo hot reload requires a stable running core (current status: {:?})",
                    inner.status
                )));
            }
            inner.child_kind
        };
        let controller = match self.active_controller().await {
            Ok(controller) => controller,
            Err(error) => {
                self.discard_staged_runtime_config(&staged);
                return Err(HotReloadBeginError::Restored(error));
            }
        };
        let kind = match child_kind {
            Some(CoreChildKind::Direct) => {
                let client = reqwest::Client::builder()
                    .no_proxy()
                    .timeout(Duration::from_secs(3))
                    .build()
                    .map_err(|error| {
                        self.discard_staged_runtime_config(&staged);
                        HotReloadBeginError::Restored(format!(
                            "failed to initialize Mihomo hot reload client: {error}"
                        ))
                    })?;
                let runtime = self
                    .begin_staged_runtime_config_transaction(staged)
                    .map_err(HotReloadBeginError::Restored)?;
                if let Err(error) = reload_runtime_config(
                    &client,
                    &controller,
                    &self.runtime_config_path,
                    "Mihomo profile hot reload",
                )
                .await
                {
                    return match self
                        .rollback_hot_reload_runtime(&client, &controller, runtime, error)
                        .await
                    {
                        Err(error) if error.contains("active configuration is uncertain") => {
                            Err(HotReloadBeginError::Uncertain(error))
                        }
                        Err(error) => Err(HotReloadBeginError::Restored(error)),
                        Ok(()) => unreachable!("rollback always returns the original reload error"),
                    };
                }
                HotReloadTransactionKind::Direct {
                    runtime,
                    controller,
                }
            }
            Some(CoreChildKind::PrivilegedLease) => {
                let launcher = self.privileged_launcher.as_ref().ok_or_else(|| {
                    self.discard_staged_runtime_config(&staged);
                    HotReloadBeginError::Restored(
                        "Mihomo profile hot reload is unavailable while TUN is active because the privileged lease has no supervisor launcher".into(),
                    )
                })?;
                let secret = controller.secret.as_deref().ok_or_else(|| {
                    self.discard_staged_runtime_config(&staged);
                    HotReloadBeginError::Restored(
                        "active privileged Mihomo lease has no generation secret".into(),
                    )
                })?;
                let candidate_payload =
                    privileged_runtime_payload(&staged.path, secret).map_err(|error| {
                        self.discard_staged_runtime_config(&staged);
                        HotReloadBeginError::Restored(error)
                    })?;
                let runtime = self
                    .begin_staged_runtime_config_transaction(staged)
                    .map_err(HotReloadBeginError::Restored)?;
                let previous_payload = match runtime.backup_path.as_deref() {
                    Some(path) => privileged_runtime_payload(path, secret),
                    None => Err(
                        "running privileged Mihomo lease has no canonical runtime to roll back"
                            .into(),
                    ),
                };
                let previous_payload = match previous_payload {
                    Ok(payload) => payload,
                    Err(error) => {
                        return match self.rollback_staged_runtime_config_transaction(runtime) {
                            Ok(()) => Err(HotReloadBeginError::Restored(error)),
                            Err(rollback_error) => Err(HotReloadBeginError::Uncertain(format!(
                                "{error}; additionally failed to restore the local runtime: {rollback_error}; effective state is uncertain"
                            ))),
                        };
                    }
                };
                match launcher.reload(candidate_payload).await {
                    Ok(_) => HotReloadTransactionKind::Privileged {
                        runtime,
                        controller,
                        previous_payload,
                    },
                    Err(SupervisorReloadError::Rejected(error)) => {
                        return match self.rollback_staged_runtime_config_transaction(runtime) {
                            Ok(()) => Err(HotReloadBeginError::Restored(error)),
                            Err(rollback_error) => Err(HotReloadBeginError::Uncertain(format!(
                                "privileged Mihomo reload was rejected, but the local runtime could not be restored: {error}; {rollback_error}; effective state is uncertain"
                            ))),
                        };
                    }
                    Err(SupervisorReloadError::Uncertain(error)) => {
                        self.commit_staged_runtime_config_transaction(runtime);
                        return Err(HotReloadBeginError::Uncertain(error));
                    }
                }
            }
            None => {
                self.discard_staged_runtime_config(&staged);
                return Err(HotReloadBeginError::Restored(
                    "running Mihomo core has no owned child mode".into(),
                ));
            }
        };
        Ok(HotReloadTransaction {
            kind,
            operation_guard,
        })
    }

    pub(crate) async fn commit_hot_reload_transaction(
        &self,
        transaction: HotReloadTransaction,
        close_connections: bool,
    ) {
        let HotReloadTransaction {
            kind,
            operation_guard,
        } = transaction;
        let (runtime, controller) = match kind {
            HotReloadTransactionKind::Direct {
                runtime,
                controller,
            }
            | HotReloadTransactionKind::Privileged {
                runtime,
                controller,
                ..
            } => (runtime, controller),
        };
        self.commit_staged_runtime_config_transaction(runtime);
        self.publish_resource_event(true);
        if close_connections {
            let client = match reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(3))
                .build()
            {
                Ok(client) => client,
                Err(error) => {
                    log::warn!("failed to initialize Mihomo connection cleanup client: {error}");
                    drop(operation_guard);
                    return;
                }
            };
            let mut request = client.delete(format!("{}/connections", controller.url));
            if let Some(secret) = controller.secret.as_deref() {
                request = request.bearer_auth(secret);
            }
            let response = request.send().await;
            let cleanup_error = match response {
                Ok(response) if response.status().is_success() => None,
                Ok(response) => Some(format!(
                    "Mihomo profile hot reload connection cleanup returned HTTP {}",
                    response.status().as_u16()
                )),
                Err(error) => Some(format!(
                    "Mihomo profile hot reload connection cleanup failed: {error}"
                )),
            };
            if let Some(error) = cleanup_error {
                log::warn!("{error}; the profile switch was already applied");
            }
        }
        drop(operation_guard);
    }

    #[cfg(all(test, unix))]
    pub(crate) async fn hot_reload_staged_runtime_config(
        &self,
        staged: StagedRuntimeConfig,
        close_connections: bool,
    ) -> Result<(), String> {
        let transaction =
            self.begin_hot_reload_staged_runtime_config(staged)
                .await
                .map_err(|error| match error {
                    HotReloadBeginError::Restored(error)
                    | HotReloadBeginError::Uncertain(error) => error,
                })?;
        self.commit_hot_reload_transaction(transaction, close_connections)
            .await;
        Ok(())
    }

    pub(crate) async fn rollback_hot_reload_transaction(
        &self,
        transaction: HotReloadTransaction,
    ) -> Result<(), String> {
        let rollback_state = self.clone();
        let (result_sender, result_receiver) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let result = rollback_state
                .rollback_hot_reload_transaction_inner(transaction)
                .await;
            let _ = result_sender.send(result);
        });
        result_receiver.await.map_err(|error| {
            format!(
                "Mihomo hot reload rollback task did not complete; effective state is uncertain: {error}"
            )
        })?
    }

    async fn rollback_hot_reload_transaction_inner(
        &self,
        transaction: HotReloadTransaction,
    ) -> Result<(), String> {
        let HotReloadTransaction {
            kind,
            operation_guard,
        } = transaction;
        let result = match kind {
            HotReloadTransactionKind::Direct {
                runtime,
                controller,
            } => {
                let client = match reqwest::Client::builder()
                    .no_proxy()
                    .timeout(Duration::from_secs(3))
                    .build()
                {
                    Ok(client) => client,
                    Err(error) => {
                        self.commit_staged_runtime_config_transaction(runtime);
                        drop(operation_guard);
                        return Err(format!(
                            "failed to initialize Mihomo rollback client: {error}; effective state is uncertain"
                        ));
                    }
                };
                let restored = self
                    .rollback_hot_reload_runtime(
                        &client,
                        &controller,
                        runtime,
                        "profile selection metadata could not be committed".into(),
                    )
                    .await;
                match restored {
                    Err(error) if error == "profile selection metadata could not be committed" => {
                        Ok(())
                    }
                    other => other,
                }
            }
            HotReloadTransactionKind::Privileged {
                runtime,
                previous_payload,
                ..
            } => {
                self.rollback_privileged_hot_reload_runtime(runtime, previous_payload)
                    .await
            }
        };
        drop(operation_guard);
        result
    }

    async fn rollback_privileged_hot_reload_runtime(
        &self,
        runtime: RuntimeConfigTransaction,
        previous_payload: String,
    ) -> Result<(), String> {
        let Some(launcher) = self.privileged_launcher.as_ref() else {
            self.commit_staged_runtime_config_transaction(runtime);
            return Err(
                "privileged Mihomo rollback has no supervisor launcher; effective state is uncertain"
                    .into(),
            );
        };
        if let Err(error) = launcher.reload(previous_payload).await {
            // The supervisor either retained the candidate or is uncertain. Keep the
            // canonical candidate as the local best-known runtime and retire its backup.
            self.commit_staged_runtime_config_transaction(runtime);
            return Err(format!(
                "privileged Mihomo rollback reload failed: {error}; effective state is uncertain"
            ));
        }
        self.rollback_staged_runtime_config_transaction(runtime)
            .map_err(|error| {
                format!(
                    "root Mihomo restored the previous runtime, but the local canonical runtime could not be restored: {error}; effective state is uncertain"
                )
            })
    }

    async fn rollback_hot_reload_runtime(
        &self,
        client: &reqwest::Client,
        controller: &ActiveController,
        transaction: RuntimeConfigTransaction,
        error: String,
    ) -> Result<(), String> {
        // The first failed request may have reached Mihomo even when no response was received.
        // Reload the immutable backup before replacing the canonical runtime file so successful
        // rollback leaves the core, runtime file, and profile index on the same configuration.
        let Some(backup_path) = transaction.backup_path.as_deref() else {
            let disk_restore = self.rollback_staged_runtime_config_transaction(transaction);
            return Err(match disk_restore {
                Ok(()) => error,
                Err(disk_error) => format!("{error}; additionally {disk_error}"),
            });
        };
        let core_restore = reload_runtime_config(
            client,
            controller,
            backup_path,
            "Mihomo profile rollback reload",
        )
        .await;
        let disk_restore = fs::rename(backup_path, &self.runtime_config_path).map_err(|error| {
            format!("failed to restore the previous Mihomo runtime configuration: {error}")
        });

        match (core_restore, disk_restore) {
            (Ok(()), Ok(())) => Err(error),
            (Err(core_error), Ok(())) => Err(format!(
                "{error}; the previous runtime was restored on disk, but Mihomo's active configuration is uncertain because rollback reload failed: {core_error}. Restart the core before changing profiles again"
            )),
            (Ok(()), Err(disk_error)) => Err(format!(
                "{error}; Mihomo reloaded the previous runtime from its backup, but {disk_error}. Restart the core before changing profiles again"
            )),
            (Err(core_error), Err(disk_error)) => Err(format!(
                "{error}; Mihomo's active configuration is uncertain because rollback reload failed: {core_error}; additionally {disk_error}. Restart the core before changing profiles again"
            )),
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test(data_root: PathBuf, sidecar_path: PathBuf) -> Self {
        Self::new(data_root, sidecar_path, None, None)
    }

    #[cfg(all(test, unix))]
    pub(crate) fn for_test_with_privileged_launcher(
        data_root: PathBuf,
        sidecar_path: PathBuf,
        launcher: Arc<dyn PrivilegedCoreLauncher>,
    ) -> Self {
        Self::new(data_root, sidecar_path, None, Some(launcher))
    }

    #[cfg(all(test, unix))]
    fn subscribe_for_test(&self) -> broadcast::Receiver<CoreSnapshot> {
        self.state_events.subscribe()
    }

    #[cfg(all(test, unix))]
    fn subscribe_resource_events_for_test(&self) -> broadcast::Receiver<bool> {
        self.resource_events.subscribe()
    }

    #[cfg(all(test, unix))]
    fn subscribe_controller_shutdown_for_test(&self) -> broadcast::Receiver<()> {
        self.controller_stream_shutdown.subscribe()
    }

    #[cfg(test)]
    pub(crate) fn subscribe_controller_stream_events_for_test(
        &self,
    ) -> broadcast::Receiver<ControllerStreamEvent> {
        self.controller_stream_events.subscribe()
    }

    #[cfg(all(test, unix))]
    pub(crate) async fn set_running_controller_for_test(&self, port: u16) {
        let mut inner = self.inner.lock().await;
        inner.status = CoreStatus::Running;
        inner.child_kind = Some(CoreChildKind::Direct);
        inner.controller_port = Some(port);
        inner.active_controller = Some(ActiveController {
            url: format!("http://127.0.0.1:{port}"),
            secret: None,
            generation: inner.generation,
        });
    }

    #[cfg(test)]
    pub(crate) async fn set_active_controller_for_test(
        &self,
        port: u16,
        secret: Option<String>,
        generation: u64,
    ) {
        let mut inner = self.inner.lock().await;
        inner.status = CoreStatus::Running;
        inner.child_kind = Some(CoreChildKind::Direct);
        inner.controller_port = Some(port);
        inner.generation = generation;
        inner.active_controller = Some(ActiveController {
            url: format!("http://127.0.0.1:{port}"),
            secret,
            generation,
        });
    }

    #[cfg(all(test, unix))]
    pub(crate) async fn set_privileged_controller_for_test(
        &self,
        port: u16,
        secret: Option<String>,
        generation: u64,
    ) {
        self.set_active_controller_for_test(port, secret, generation)
            .await;
        self.inner.lock().await.child_kind = Some(CoreChildKind::PrivilegedLease);
    }

    #[cfg(test)]
    pub(crate) async fn snapshot_for_test(&self) -> Result<CoreSnapshot, String> {
        self.snapshot().await
    }

    #[cfg(all(test, unix))]
    async fn pause_next_operation_for_test(&self, barrier: Arc<tokio::sync::Barrier>) {
        *self.operation_pause.lock().await = Some(barrier);
    }

    #[cfg(all(test, unix))]
    async fn pause_restart_validation_for_test(
        &self,
        reached: Arc<tokio::sync::Barrier>,
        resume: Arc<tokio::sync::Notify>,
    ) {
        *self.restart_validation_pause.lock().await = Some(TestPause { reached, resume });
    }

    #[cfg(all(test, unix))]
    async fn pause_delayed_rollback_for_test(
        &self,
        reached: Arc<tokio::sync::Barrier>,
        resume: Arc<tokio::sync::Notify>,
    ) {
        *self.delayed_rollback_pause.lock().await = Some(TestPause { reached, resume });
    }

    #[cfg(all(test, unix))]
    pub(crate) fn skip_health_check_for_test(&self) {
        self.skip_health_check.store(true, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) async fn stop_for_test(&self) -> Result<(), String> {
        self.stop_operation().await.map(|_| ())
    }

    #[cfg(all(test, unix))]
    fn delay_health_commit_for_test(&self) {
        self.delay_health_commit.store(true, Ordering::Relaxed);
    }

    #[cfg(all(test, unix))]
    pub(crate) fn force_health_failures_for_test(&self, failures: usize) {
        self.forced_health_failures
            .store(failures, Ordering::Relaxed);
    }
}

async fn recover_after_exit(app: AppHandle) {
    let profiles = app.state::<crate::profiles::ProfileState>();
    let _lock = profiles.lock_mutations().await;
    let core = app.state::<CoreState>();
    let current = core.raw_snapshot().await;
    // A concurrent manual stop, profile rollback or successful restart supersedes this event.
    if core.is_closing()
        || !matches!(
            current.status,
            CoreStatus::RestartPending | CoreStatus::Failed
        )
    {
        return;
    }
    let proxy = app.state::<crate::sys::SystemProxyState>();
    #[cfg(windows)]
    crate::windows::tun::clear(&app, &profiles);
    let was_enabled = proxy.snapshot().await.enabled;
    if let Err(error) = crate::sys::release_after_core_exit(&app).await {
        log::error!("system proxy recovery failed: {error}");
    }
    let config = app.state::<ConfigState>();
    #[cfg(target_os = "macos")]
    {
        let dns = app.state::<crate::tun::dns::DnsOwnershipState>();
        if let Err(error) = dns.restore().await {
            log::error!("DNS recovery failed: {error}");
        }
        let tun = app.state::<crate::tun::commands::TunCommandState>();
        if let Ok(snapshot) =
            crate::tun::commands::read_tun_state_snapshot(&tun, &config, &core).await
        {
            let _ = app.emit("tun://state-changed", snapshot);
        }
    }
    if current.status != CoreStatus::RestartPending || core.is_closing() {
        return;
    }
    let result = async {
        profiles.recover_pending_transaction(&config)?;
        let runtime = profiles.selected_runtime_config(&config)?;
        if tun_enabled(&runtime) {
            return Err(
                "TUN stopped unexpectedly. Restart manually to authorize a new session."
                    .to_string(),
            );
        }
        core.start_operation_with_runtime_config(runtime)
            .await
            .map(|_| ())
    }
    .await;
    match result {
        Ok(()) if was_enabled => crate::sys::restore_system_proxy(app.clone()).await,
        Ok(()) => {}
        Err(error) => {
            let mut inner = core.inner.lock().await;
            if inner.status == CoreStatus::RestartPending {
                fail_start(&mut inner, error);
                core.publish_state_change(core.snapshot_locked(&inner));
            }
        }
    }
}

#[cfg(target_os = "macos")]
pub fn new_packaged_core_state(
    app: &AppHandle,
    data_root: PathBuf,
    launcher: Arc<crate::tun::client::ProductionTunLauncher>,
) -> Result<CoreState, String> {
    let resource_dir = app
        .path()
        .resource_dir()
        .map_err(|error| format!("failed to locate application resources: {error}"))?;
    let sidecar = crate::tun::paths::verified_sidecar(&resource_dir)?;
    Ok(CoreState::new(
        data_root,
        sidecar,
        Some(app.clone()),
        Some(launcher),
    ))
}

fn allocate_loopback_port() -> Result<u16, String> {
    TcpListener::bind("127.0.0.1:0")
        .map_err(|error| format!("failed to allocate Mihomo controller port: {error}"))?
        .local_addr()
        .map(|address| address.port())
        .map_err(|error| format!("failed to read Mihomo controller port: {error}"))
}

fn allocate_distinct_loopback_port(
    attempted: &std::collections::HashSet<u16>,
) -> Result<u16, String> {
    for _ in 0..32 {
        let port = allocate_loopback_port()?;
        if !attempted.contains(&port) {
            return Ok(port);
        }
    }
    Err("failed to allocate a fresh Mihomo controller port for retry".into())
}

fn core_command(path: &Path) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(path);
    #[cfg(windows)]
    command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    #[cfg(unix)]
    // The sidecar is the process-group leader, so lifecycle cleanup also reaches descendants.
    unsafe {
        command.pre_exec(|| {
            if libc::setpgid(0, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command
}

async fn validate_core_config(sidecar: &Path, config: &Path) -> Result<(), String> {
    let mut child = core_command(sidecar)
        .arg("-t")
        .arg("-f")
        .arg(config)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("failed to validate Mihomo runtime configuration: {error}"))?;
    match timeout(VALIDATION_TIMEOUT, child.wait()).await {
        Ok(Ok(status)) if status.success() => Ok(()),
        Ok(Ok(status)) => Err(format!(
            "Mihomo rejected generated runtime configuration with status {status}"
        )),
        Ok(Err(error)) => Err(format!(
            "failed while validating Mihomo runtime configuration: {error}"
        )),
        Err(_) => {
            stop_child(child).await;
            Err("Mihomo runtime configuration validation timed out".into())
        }
    }
}

async fn wait_for_health(port: u16, secret: Option<&str>) -> Result<(), String> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(200))
        .build()
        .map_err(|error| format!("failed to create Mihomo health client: {error}"))?;
    let url = format!("http://127.0.0.1:{port}/version");
    for _ in 0..HEALTH_ATTEMPTS {
        let mut request = client.get(&url);
        if let Some(secret) = secret {
            request = request.bearer_auth(secret);
        }
        if let Ok(response) = request.send().await {
            if response.status().is_success()
                && response
                    .json::<Value>()
                    .await
                    .ok()
                    .and_then(|body| {
                        body.get("version")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })
                    .is_some_and(|version| !version.is_empty())
            {
                return Ok(());
            }
        }
        sleep(HEALTH_DELAY).await;
    }
    Err("Mihomo did not become healthy before the startup timeout".into())
}

async fn stop_owned_child(child: Child, kind: CoreChildKind) -> Result<(), String> {
    if kind == CoreChildKind::Direct {
        stop_child(child).await;
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    return stop_privileged_lease(child).await;
    #[cfg(windows)]
    Err("Privileged leases are unavailable on Windows".into())
}

#[cfg(target_os = "macos")]
async fn stop_privileged_lease(mut child: Child) -> Result<(), String> {
    let process_group = child.id().map(|pid| pid as i32).filter(|pid| *pid > 1);
    terminate_process_group(process_group, libc::SIGTERM);
    match timeout(PRIVILEGED_LEASE_STOP_TIMEOUT, child.wait()).await {
        Ok(Ok(status)) if status.success() => Ok(()),
        Ok(Ok(status)) => Err(format!(
            "privileged Mihomo cleanup was not acknowledged by the supervisor (lease status {status})"
        )),
        Ok(Err(error)) => Err(format!(
            "failed while awaiting privileged Mihomo cleanup acknowledgement: {error}"
        )),
        Err(_) => {
            terminate_process_group(process_group, libc::SIGKILL);
            let _ = timeout(PROCESS_TERM_TIMEOUT, child.wait()).await;
            Err("privileged Mihomo cleanup acknowledgement timed out; cleanup state is uncertain".into())
        }
    }
}
async fn stop_child(mut child: Child) {
    #[cfg(unix)]
    {
        let process_group = child.id().map(|pid| pid as i32);
        terminate_process_group(process_group, libc::SIGTERM);
        let _ = timeout(PROCESS_TERM_TIMEOUT, child.wait()).await;
        // The leader may have already exited while a descendant survived TERM.
        terminate_process_group(process_group, libc::SIGKILL);
        let _ = timeout(PROCESS_TERM_TIMEOUT, child.wait()).await;
    }
    #[cfg(not(unix))]
    {
        if let Err(error) = child.kill().await {
            if error.kind() != std::io::ErrorKind::InvalidInput {
                log::warn!("failed to stop owned Mihomo child: {error}");
            }
        }
        let _ = timeout(PROCESS_TERM_TIMEOUT, child.wait()).await;
    }
}

#[cfg(unix)]
fn terminate_process_group(process_group: Option<i32>, signal: i32) {
    let Some(process_group) = process_group else {
        return;
    };
    // A negative PID addresses only the sidecar's dedicated process group.
    let result = unsafe { libc::kill(-process_group, signal) };
    if result == -1 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::ESRCH) {
            log::warn!("failed to signal Mihomo process group {process_group}: {error}");
        }
    }
}

fn refresh_unexpected_exit(inner: &mut CoreInner) -> Result<bool, String> {
    let Some(child) = inner.child.as_mut() else {
        return Ok(false);
    };
    let Some(status) = child
        .try_wait()
        .map_err(|error| format!("failed to inspect Mihomo child: {error}"))?
    else {
        return Ok(false);
    };

    inner.child = None;
    let child_kind = inner.child_kind.take();
    inner.controller_port = None;
    inner.active_controller = None;
    inner.restart_count = inner.restart_count.saturating_add(1);
    inner.last_error = Some(core_child_exit_error(
        child_kind,
        &status,
        "after readiness",
    ));
    inner.status = if inner.restart_count >= MAX_UNEXPECTED_RESTARTS {
        CoreStatus::Failed
    } else {
        CoreStatus::RestartPending
    };
    Ok(true)
}

fn core_child_exit_error(
    child_kind: Option<CoreChildKind>,
    status: &std::process::ExitStatus,
    context: &str,
) -> String {
    #[cfg(target_os = "macos")]
    if child_kind == Some(CoreChildKind::PrivilegedLease) {
        return crate::tun::client::lease_status_error(status, context);
    }
    #[cfg(windows)]
    let _ = (child_kind, context);
    format!("Mihomo exited unexpectedly with status {status}")
}

fn fail_start(inner: &mut CoreInner, error: String) {
    inner.child = None;
    inner.child_kind = None;
    inner.controller_port = None;
    inner.active_controller = None;
    inner.status = CoreStatus::Failed;
    inner.last_error = Some(error);
    inner.generation = inner.generation.wrapping_add(1);
}

fn requires_privileged_lease(config: &Value) -> bool {
    cfg!(target_os = "macos") && tun_enabled(config)
}

fn tun_enabled(config: &Value) -> bool {
    config
        .get("tun")
        .and_then(Value::as_object)
        .and_then(|tun| tun.get("enable"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn generation_secret() -> Result<String, String> {
    let mut bytes = [0_u8; 32];
    getrandom::getrandom(&mut bytes)
        .map_err(|error| format!("failed to create TUN generation secret: {error}"))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}
fn controller_secret_from_config(config: &Value) -> Result<Option<String>, String> {
    match config.get("secret") {
        Some(Value::String(secret)) if !secret.is_empty() => Ok(Some(secret.clone())),
        Some(Value::String(_)) | None => Ok(None),
        Some(_) => Err("Mihomo runtime controller secret must be a string".into()),
    }
}

async fn reload_runtime_config(
    client: &reqwest::Client,
    controller: &ActiveController,
    runtime_path: &Path,
    operation: &str,
) -> Result<(), String> {
    let mut request = client
        .put(format!("{}/configs", controller.url))
        .json(&serde_json::json!({
            "path": runtime_path.display().to_string()
        }));
    if let Some(secret) = controller.secret.as_deref() {
        request = request.bearer_auth(secret);
    }
    let response = request
        .send()
        .await
        .map_err(|error| format!("{operation} failed: {error}"))?;
    if response.status().is_success() {
        Ok(())
    } else {
        Err(format!(
            "{operation} returned HTTP {}",
            response.status().as_u16()
        ))
    }
}

fn privileged_runtime_payload(path: &Path, generation_secret: &str) -> Result<String, String> {
    let bytes = fs::read(path)
        .map_err(|error| format!("failed to read validated TUN runtime candidate: {error}"))?;
    let mut payload: Value = serde_yaml::from_slice(&bytes)
        .map_err(|error| format!("failed to parse validated TUN runtime: {error}"))?;
    let object = payload
        .as_object_mut()
        .ok_or_else(|| "validated TUN runtime configuration must be an object".to_string())?;
    object.insert(
        "secret".into(),
        Value::String(generation_secret.to_string()),
    );
    object.remove("external-controller-unix");
    object.remove("external-controller-tls");
    serde_yaml::to_string(&payload)
        .map_err(|error| format!("failed to serialize privileged TUN payload: {error}"))
}

fn write_runtime_config_to(
    destination: &Path,
    mut config: Value,
    controller: &str,
) -> Result<(), String> {
    let config_object = config
        .as_object_mut()
        .ok_or_else(|| "generated Mihomo runtime configuration must be an object".to_string())?;
    config_object.insert(
        "external-controller".into(),
        Value::String(controller.to_string()),
    );
    config_object.remove("external-controller-pipe");
    config_object.remove("external-controller-unix");
    let serialized = serde_yaml::to_string(&config)
        .map_err(|error| format!("failed to serialize Mihomo runtime configuration: {error}"))?;
    write_atomically(destination, serialized.as_bytes())
}

fn write_atomically(destination: &Path, contents: &[u8]) -> Result<(), String> {
    let parent = destination.parent().ok_or_else(|| {
        format!(
            "runtime config path has no parent: {}",
            destination.display()
        )
    })?;
    fs::create_dir_all(parent).map_err(|error| {
        format!(
            "failed to create runtime directory {}: {error}",
            parent.display()
        )
    })?;

    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let file_name = destination
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("invalid runtime config path: {}", destination.display()))?;
    let temporary = destination.with_file_name(format!(
        ".{file_name}.{}.{}.tmp",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(|error| format!("failed to create {}: {error}", temporary.display()))?;
        file.write_all(contents)
            .map_err(|error| format!("failed to write {}: {error}", temporary.display()))?;
        file.sync_all()
            .map_err(|error| format!("failed to sync {}: {error}", temporary.display()))?;
        fs::rename(&temporary, destination).map_err(|error| {
            format!(
                "failed to activate runtime configuration {}: {error}",
                destination.display()
            )
        })
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

async fn command_snapshot(state: &CoreState) -> Result<CoreSnapshot, String> {
    state.snapshot().await
}

async fn emit_if_changed(state: &CoreState, before: &CoreSnapshot) -> Result<CoreSnapshot, String> {
    let after = state.snapshot().await?;
    if &after != before {
        state.publish_state_change(after.clone());
    }
    Ok(after)
}

#[tauri::command]
pub async fn get_core_state(state: State<'_, CoreState>) -> Result<CoreSnapshot, String> {
    state.get_operation().await
}

async fn apply_outbound_mode(
    config: &ConfigState,
    profiles: &crate::profiles::ProfileState,
    core: &CoreState,
    mode: &str,
    before_commit: impl FnOnce(),
) -> Result<Value, String> {
    if !matches!(mode, "rule" | "global" | "direct") {
        return Err("invalid outbound mode".into());
    }
    let _lock = profiles.lock_mutations().await;
    profiles.recover_pending_transaction(config)?;
    let (previous, revision) = config.controlled_mihomo_config_with_revision()?;
    let mut candidate = previous.clone();
    candidate["mode"] = Value::String(mode.into());
    let previous_runtime = profiles.selected_runtime_config_with_controlled(config, previous)?;
    let candidate_runtime =
        profiles.selected_runtime_config_with_controlled(config, candidate.clone())?;
    let transaction = core
        .begin_apply_runtime_transaction(candidate_runtime, previous_runtime)
        .await
        .map_err(|error| match error {
            ApplyRuntimeBeginError::Restored { message, .. } => message,
            ApplyRuntimeBeginError::Uncertain { message, .. } => {
                format!("{message}; runtime recovery is uncertain")
            }
        })?;
    before_commit();
    let failure = match config.set_controlled_mihomo_config_if_revision(candidate, revision) {
        Ok(Some((committed, _))) => {
            core.commit_apply_runtime_transaction(transaction).await;
            return Ok(crate::config::public_mihomo_config(committed));
        }
        Ok(None) => "configuration changed concurrently; retry the mode change".to_string(),
        Err(error) => error,
    };
    match core.rollback_apply_runtime_transaction(transaction).await {
        Ok(_) => Err(failure),
        Err(error) => Err(format!(
            "{failure}; runtime rollback failed: {}",
            error.message
        )),
    }
}

#[tauri::command]
pub async fn set_outbound_mode(
    app: AppHandle,
    config: State<'_, ConfigState>,
    profiles: State<'_, crate::profiles::ProfileState>,
    state: State<'_, CoreState>,
    mode: String,
) -> Result<Value, String> {
    let committed = apply_outbound_mode(&config, &profiles, &state, &mode, || {}).await?;
    if let Err(error) = app.emit("config://mihomo-changed", &committed) {
        log::warn!("failed to publish committed outbound mode: {error}");
    }
    Ok(committed)
}

#[tauri::command]
pub async fn start_core(
    app: AppHandle,
    config: State<'_, ConfigState>,
    profiles: State<'_, crate::profiles::ProfileState>,
    state: State<'_, CoreState>,
) -> Result<CoreSnapshot, String> {
    let snapshot = profiles
        .start_core_with_selected_profile(&config, &state)
        .await?;
    #[cfg(target_os = "macos")]
    crate::tun::commands::reconcile_owned_dns_stable(
        &app.state::<crate::tun::dns::DnsOwnershipState>(),
        &config,
        &state,
    )
    .await?;
    #[cfg(windows)]
    let _ = app;
    Ok(snapshot)
}

#[tauri::command]
pub async fn stop_core(
    app: AppHandle,
    profiles: State<'_, crate::profiles::ProfileState>,
    state: State<'_, CoreState>,
) -> Result<CoreSnapshot, String> {
    let _lock = profiles.lock_mutations().await;
    crate::sys::disable_system_proxy_before_stop(&app).await?;
    let snapshot = state.stop_operation().await?;
    #[cfg(windows)]
    crate::windows::tun::clear(&app, &profiles);
    #[cfg(target_os = "macos")]
    app.state::<crate::tun::dns::DnsOwnershipState>()
        .restore()
        .await?;
    Ok(snapshot)
}

#[tauri::command]
pub async fn restart_core(
    app: AppHandle,
    config: State<'_, ConfigState>,
    profiles: State<'_, crate::profiles::ProfileState>,
    state: State<'_, CoreState>,
) -> Result<CoreSnapshot, String> {
    let snapshot = profiles
        .restart_core_with_selected_profile(&config, &state)
        .await?;
    #[cfg(target_os = "macos")]
    crate::tun::commands::reconcile_owned_dns_stable(
        &app.state::<crate::tun::dns::DnsOwnershipState>(),
        &config,
        &state,
    )
    .await?;
    #[cfg(windows)]
    let _ = app;
    Ok(snapshot)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::config::ConfigState;
    use std::{fs, os::unix::fs::PermissionsExt, path::Path, sync::OnceLock};
    use tokio::time::{sleep, Duration};

    #[tokio::test]
    async fn public_snapshot_does_not_expose_controller_capability() {
        let directory = tempfile::tempdir().unwrap();
        let state = CoreState::for_test(
            directory.path().join("runtime"),
            directory.path().join("mihomo"),
        );
        state
            .set_active_controller_for_test(7890, Some("private-secret".into()), 7)
            .await;

        let snapshot = serde_json::to_value(state.snapshot_for_test().await.unwrap()).unwrap();
        let object = snapshot.as_object().unwrap();
        assert!(!object.contains_key("controller_url"));
        assert!(!snapshot.to_string().contains("127.0.0.1:7890"));
        assert!(!snapshot.to_string().contains("private-secret"));
    }

    #[tokio::test]
    async fn mode_change_commits_config_and_stopped_runtime_together() {
        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("validator");
        fake_core(&sidecar, false);
        let config = ConfigState::new(directory.path().to_path_buf());
        let profiles = crate::profiles::ProfileState::new(directory.path().to_path_buf());
        let core = CoreState::for_test(directory.path().join("runtime"), sidecar);
        let result = apply_outbound_mode(&config, &profiles, &core, "global", || {})
            .await
            .unwrap();
        assert_eq!(result["mode"], "global");
        assert!(result.get("secret").is_none());
        assert_eq!(config.controlled_mihomo_config().unwrap()["mode"], "global");
        assert_eq!(core.runtime_config().unwrap()["mode"], "global");
        assert!(!core.is_running().await.unwrap());
    }

    #[tokio::test]
    async fn mode_conflict_restores_runtime_and_preserves_concurrent_settings() {
        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("validator");
        fake_core(&sidecar, false);
        let config = ConfigState::new(directory.path().to_path_buf());
        config
            .patch_controlled_mihomo_config(serde_json::json!({"mode": "rule"}))
            .unwrap();
        let profiles = crate::profiles::ProfileState::new(directory.path().to_path_buf());
        let core = CoreState::for_test(directory.path().join("runtime"), sidecar);
        let runtime = core.runtime_config_path();
        fs::create_dir_all(runtime.parent().unwrap()).unwrap();
        fs::write(&runtime, "mode: rule\n").unwrap();
        let error = apply_outbound_mode(&config, &profiles, &core, "global", || {
            config
                .patch_controlled_mihomo_config(serde_json::json!({"log-level": "debug"}))
                .unwrap();
        })
        .await
        .unwrap_err();
        assert!(error.contains("concurrently"));
        let stored = config.controlled_mihomo_config().unwrap();
        assert_eq!(stored["mode"], "rule");
        assert_eq!(stored["log-level"], "debug");
        assert_eq!(core.runtime_config().unwrap()["mode"], "rule");
    }

    #[tokio::test]
    async fn rejected_mode_does_not_write_configuration() {
        let directory = tempfile::tempdir().unwrap();
        let config = ConfigState::new(directory.path().to_path_buf());
        let profiles = crate::profiles::ProfileState::new(directory.path().to_path_buf());
        let core = CoreState::for_test(
            directory.path().join("runtime"),
            directory.path().join("missing"),
        );
        assert!(
            apply_outbound_mode(&config, &profiles, &core, "invalid", || {})
                .await
                .is_err()
        );
        assert!(!directory.path().join("config/mihomo.yaml").exists());
    }

    fn fake_core(path: &Path, exits_after_first_health_check: bool) {
        let script = format!(
            r#"#!/bin/sh
if [ "$1" = "-t" ]; then
  exit 0
fi
config=""
while [ "$#" -gt 0 ]; do
  if [ "$1" = "-f" ]; then config="$2"; shift 2; continue; fi
  shift
done
port=$(sed -n 's/^external-controller: 127.0.0.1:\([0-9][0-9]*\)$/\1/p' "$config")
exec /usr/bin/env python3 - "$port" <<'PY'
import socket, sys, time
server = socket.socket()
server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
server.bind(('127.0.0.1', int(sys.argv[1])))
server.listen(8)
while True:
    connection, _ = server.accept()
    try:
        connection.recv(4096)
        connection.sendall(b'HTTP/1.1 200 OK\r\nContent-Length: 18\r\n\r\n{{"version":"fake"}}')
    except OSError:
        pass
    finally:
        connection.close()
    if '{exits_after_first_health_check}' == 'true':
        time.sleep(0.5)
        break
PY
"#
        );
        fs::write(path, script).unwrap();
        let mut permissions = fs::metadata(path).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(path, permissions).unwrap();
    }

    fn fake_core_rejecting_global_runtime(path: &Path) {
        fake_core(path, false);
        let script = fs::read_to_string(path).unwrap().replace(
            "port=$(sed",
            "if grep -q '^mode: global$' \"$config\"; then exit 9; fi\nport=$(sed",
        );
        fs::write(path, script).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn fake_core_test_lock() -> &'static tokio::sync::Mutex<()> {
        static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
    }

    fn hanging_validator(path: &Path) {
        fs::write(
            path,
            "#!/bin/sh\nif [ \"$1\" = \"-t\" ]; then sh -c 'trap \"\" TERM; while :; do sleep 1; done' & echo $! > \"$0.descendant\"; trap 'exit 0' TERM; while :; do sleep 1; done; fi\nexit 0\n",
        )
        .unwrap();
        let mut permissions = fs::metadata(path).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(path, permissions).unwrap();
    }

    fn long_running_core(path: &Path) {
        fs::write(
            path,
            "#!/bin/sh\nif [ \"$1\" = \"-t\" ]; then exit 0; fi\nsleep 30\n",
        )
        .unwrap();
        let mut permissions = fs::metadata(path).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(path, permissions).unwrap();
    }

    fn exits_immediately_after_health(path: &Path) {
        let script = r#"#!/bin/sh
if [ "$1" = "-t" ]; then exit 0; fi
count_file="$0.count"
count=0
if [ -f "$count_file" ]; then count=$(cat "$count_file"); fi
echo $((count + 1)) > "$count_file"
config=""
while [ "$#" -gt 0 ]; do
  if [ "$1" = "-f" ]; then config="$2"; shift 2; continue; fi
  shift
done
port=$(sed -n 's/^external-controller: 127.0.0.1:\([0-9][0-9]*\)$/\1/p' "$config")
exec /usr/bin/env python3 - "$port" <<'PY'
import socket, sys
server = socket.socket()
server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
server.bind(('127.0.0.1', int(sys.argv[1])))
server.listen(1)
connection, _ = server.accept()
connection.recv(4096)
connection.sendall(b'HTTP/1.1 200 OK\r\nContent-Length: 18\r\n\r\n{"version":"fake"}')
connection.close()
PY
"#;
        fs::write(path, script).unwrap();
        let mut permissions = fs::metadata(path).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(path, permissions).unwrap();
    }

    #[test]
    fn core_state_tracks_its_runtime_paths() {
        let directory = tempfile::tempdir().unwrap();
        let state = CoreState::for_test(
            directory.path().to_path_buf(),
            directory.path().join("mihomo"),
        );

        assert_eq!(
            state.runtime_config_path(),
            directory.path().join("data/runtime/config.yaml")
        );
    }

    #[test]
    fn reads_the_generated_runtime_configuration_as_json() {
        let directory = tempfile::tempdir().unwrap();
        let state = CoreState::for_test(
            directory.path().to_path_buf(),
            directory.path().join("mihomo"),
        );
        let runtime_config = state.runtime_config_path();
        fs::create_dir_all(runtime_config.parent().unwrap()).unwrap();
        fs::write(
            &runtime_config,
            "proxy-groups:\n  - name: Primary\n    url: https://example.test/health\n",
        )
        .unwrap();

        assert_eq!(
            state.runtime_config().unwrap()["proxy-groups"][0]["name"],
            "Primary"
        );
    }

    #[tokio::test]
    async fn candidate_validation_preserves_the_active_runtime_until_activation() {
        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("fake-mihomo");
        fake_core(&sidecar, false);
        let state = CoreState::for_test(directory.path().to_path_buf(), sidecar);
        let runtime = state.runtime_config_path();
        fs::create_dir_all(runtime.parent().unwrap()).unwrap();
        fs::write(&runtime, "mode: direct\n").unwrap();

        let candidate = state
            .stage_runtime_config(serde_json::json!({
                "mode": "rule",
                "external-controller": "must-not-survive"
            }))
            .await
            .unwrap();

        assert_eq!(fs::read_to_string(&runtime).unwrap(), "mode: direct\n");
        state.activate_staged_runtime_config(candidate).unwrap();
        let active = fs::read_to_string(&runtime).unwrap();
        assert!(active.contains("mode: rule"));
        assert!(active.contains("external-controller: 127.0.0.1:"));
        assert!(!active.contains("must-not-survive"));
    }

    #[tokio::test]
    async fn privileged_hot_reload_commits_through_the_supervisor_without_http_reload() {
        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("validator");
        fake_core(&sidecar, false);
        let launcher = fake_privileged_launcher(directory.path(), 0);
        let state = CoreState::new(
            directory.path().join("runtime-root"),
            sidecar,
            None,
            Some(launcher.clone()),
        );
        let runtime = state.runtime_config_path();
        fs::create_dir_all(runtime.parent().unwrap()).unwrap();
        fs::write(&runtime, "mode: rule\ntun:\n  enable: true\n").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        state
            .set_privileged_controller_for_test(
                listener.local_addr().unwrap().port(),
                Some("root-generation-secret".into()),
                1,
            )
            .await;
        let candidate = state
            .stage_runtime_config(serde_json::json!({
                "mode": "global",
                "tun": { "enable": true }
            }))
            .await
            .unwrap();
        let transaction = state
            .begin_hot_reload_staged_runtime_config(candidate)
            .await
            .unwrap();
        state
            .commit_hot_reload_transaction(transaction, false)
            .await;

        let payloads = launcher.reload_payloads.lock().unwrap();
        assert_eq!(payloads.len(), 1);
        let payload: Value = serde_yaml::from_str(&payloads[0]).unwrap();
        assert_eq!(payload["mode"], "global");
        assert_eq!(payload["secret"], "root-generation-secret");
        let canonical = fs::read_to_string(&runtime).unwrap();
        assert!(canonical.contains("mode: global"));
        assert!(!canonical.contains("root-generation-secret"));
        assert!(matches!(
            listener.accept(),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock
        ));
    }

    #[tokio::test]
    async fn privileged_hot_reload_rollback_reloads_the_previous_root_revision() {
        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("validator");
        fake_core(&sidecar, false);
        let launcher = fake_privileged_launcher(directory.path(), 0);
        let state = CoreState::new(
            directory.path().join("runtime-root"),
            sidecar,
            None,
            Some(launcher.clone()),
        );
        let runtime = state.runtime_config_path();
        fs::create_dir_all(runtime.parent().unwrap()).unwrap();
        fs::write(&runtime, "mode: rule\ntun:\n  enable: true\n").unwrap();
        state
            .set_privileged_controller_for_test(7890, Some("generation-secret".into()), 1)
            .await;
        let candidate = state
            .stage_runtime_config(serde_json::json!({
                "mode": "global",
                "tun": { "enable": true }
            }))
            .await
            .unwrap();
        let transaction = state
            .begin_hot_reload_staged_runtime_config(candidate)
            .await
            .unwrap();

        state
            .rollback_hot_reload_transaction(transaction)
            .await
            .unwrap();

        assert_eq!(launcher.runtime_revision.load(Ordering::SeqCst), 3);
        let payloads = launcher.reload_payloads.lock().unwrap();
        assert_eq!(payloads.len(), 2);
        let rollback: Value = serde_yaml::from_str(&payloads[1]).unwrap();
        assert_eq!(rollback["mode"], "rule");
        assert_eq!(rollback["secret"], "generation-secret");
        assert!(fs::read_to_string(runtime).unwrap().contains("mode: rule"));
    }

    #[tokio::test]
    async fn privileged_hot_reload_rollback_continues_after_waiter_cancellation() {
        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("validator");
        fake_core(&sidecar, false);
        let launcher = fake_privileged_launcher(directory.path(), 0);
        let state = CoreState::new(
            directory.path().join("runtime-root"),
            sidecar,
            None,
            Some(launcher.clone()),
        );
        let runtime = state.runtime_config_path();
        fs::create_dir_all(runtime.parent().unwrap()).unwrap();
        fs::write(&runtime, "mode: rule\ntun:\n  enable: true\n").unwrap();
        state
            .set_privileged_controller_for_test(7890, Some("generation-secret".into()), 1)
            .await;
        let candidate = state
            .stage_runtime_config(serde_json::json!({
                "mode": "global",
                "tun": { "enable": true }
            }))
            .await
            .unwrap();
        let transaction = state
            .begin_hot_reload_staged_runtime_config(candidate)
            .await
            .unwrap();
        let reached = Arc::new(tokio::sync::Barrier::new(2));
        let resume = Arc::new(tokio::sync::Notify::new());
        *launcher.reload_pause.lock().await = Some(TestPause {
            reached: Arc::clone(&reached),
            resume: Arc::clone(&resume),
        });

        let rollback_state = state.clone();
        let waiter = tokio::spawn(async move {
            rollback_state
                .rollback_hot_reload_transaction(transaction)
                .await
        });
        reached.wait().await;
        waiter.abort();
        assert!(waiter.await.unwrap_err().is_cancelled());
        resume.notify_one();

        timeout(Duration::from_secs(1), async {
            loop {
                if fs::read_to_string(&runtime).unwrap().contains("mode: rule") {
                    break;
                }
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("detached privileged rollback did not restore the canonical runtime");
        assert_eq!(launcher.runtime_revision.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn privileged_begin_rejection_restores_local_runtime_and_rollback_failure_is_uncertain() {
        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("validator");
        fake_core(&sidecar, false);
        let launcher = fake_privileged_launcher(directory.path(), 0);
        let state = CoreState::new(
            directory.path().join("runtime-root"),
            sidecar,
            None,
            Some(launcher.clone()),
        );
        let runtime = state.runtime_config_path();
        fs::create_dir_all(runtime.parent().unwrap()).unwrap();
        fs::write(&runtime, "mode: rule\ntun:\n  enable: true\n").unwrap();
        state
            .set_privileged_controller_for_test(7890, Some("generation-secret".into()), 1)
            .await;
        launcher
            .reload_failures
            .lock()
            .unwrap()
            .push_back(SupervisorReloadError::Rejected("validation failed".into()));
        let rejected = state
            .stage_runtime_config(serde_json::json!({
                "mode": "global",
                "tun": { "enable": true }
            }))
            .await
            .unwrap();

        assert!(matches!(
            state.begin_hot_reload_staged_runtime_config(rejected).await,
            Err(HotReloadBeginError::Restored(error)) if error.contains("validation failed")
        ));
        assert!(fs::read_to_string(&runtime).unwrap().contains("mode: rule"));

        let candidate = state
            .stage_runtime_config(serde_json::json!({
                "mode": "global",
                "tun": { "enable": true }
            }))
            .await
            .unwrap();
        let transaction = state
            .begin_hot_reload_staged_runtime_config(candidate)
            .await
            .unwrap();
        launcher
            .reload_failures
            .lock()
            .unwrap()
            .push_back(SupervisorReloadError::Rejected("rollback rejected".into()));

        let error = state
            .rollback_hot_reload_transaction(transaction)
            .await
            .unwrap_err();

        assert!(error.contains("effective state is uncertain"));
        assert!(fs::read_to_string(runtime)
            .unwrap()
            .contains("mode: global"));
    }

    #[tokio::test]
    async fn direct_hot_reload_still_activates_runtime_through_configs() {
        use std::io::Read;

        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("validator");
        fake_core(&sidecar, false);
        let state = CoreState::for_test(directory.path().join("runtime-root"), sidecar);
        let runtime = state.runtime_config_path();
        fs::create_dir_all(runtime.parent().unwrap()).unwrap();
        fs::write(&runtime, "mode: direct\n").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut bytes = [0_u8; 4096];
            let size = stream.read(&mut bytes).unwrap();
            stream
                .write_all(
                    b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .unwrap();
            String::from_utf8_lossy(&bytes[..size]).into_owned()
        });
        state
            .set_active_controller_for_test(port, Some("direct-secret".into()), 1)
            .await;
        let candidate = state
            .stage_runtime_config(serde_json::json!({ "mode": "global" }))
            .await
            .unwrap();

        state
            .hot_reload_staged_runtime_config(candidate, false)
            .await
            .unwrap();

        let request = server.join().unwrap();
        assert!(request.contains("PUT /configs HTTP/1.1"));
        assert!(request
            .to_ascii_lowercase()
            .contains("authorization: bearer direct-secret"));
        assert!(request.contains(&runtime.display().to_string()));
        assert!(fs::read_to_string(runtime)
            .unwrap()
            .contains("mode: global"));
    }

    #[tokio::test]
    async fn unified_apply_routes_stable_direct_to_hot_reload_and_stopped_to_staging() {
        use std::io::Read;

        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("validator");
        fake_core(&sidecar, false);
        let state = CoreState::for_test(directory.path().join("runtime-root"), sidecar.clone());
        let runtime = state.runtime_config_path();
        fs::create_dir_all(runtime.parent().unwrap()).unwrap();
        fs::write(&runtime, "mode: rule\n").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut bytes = [0_u8; 4096];
            let size = stream.read(&mut bytes).unwrap();
            stream
                .write_all(
                    b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .unwrap();
            String::from_utf8_lossy(&bytes[..size]).into_owned()
        });
        state.set_active_controller_for_test(port, None, 1).await;

        let transaction = state
            .begin_apply_runtime_transaction(
                serde_json::json!({ "mode": "global" }),
                serde_json::json!({ "mode": "rule" }),
            )
            .await
            .unwrap();
        assert!(matches!(transaction, ApplyRuntimeTransaction::HotReload(_)));
        state.commit_apply_runtime_transaction(transaction).await;
        assert!(server.join().unwrap().contains("PUT /configs HTTP/1.1"));

        let stopped = CoreState::for_test(directory.path().join("stopped-root"), sidecar);
        let stopped_runtime = stopped.runtime_config_path();
        fs::create_dir_all(stopped_runtime.parent().unwrap()).unwrap();
        fs::write(&stopped_runtime, "mode: rule\n").unwrap();
        let transaction = stopped
            .begin_apply_runtime_transaction(
                serde_json::json!({ "mode": "global" }),
                serde_json::json!({ "mode": "rule" }),
            )
            .await
            .unwrap();
        assert!(matches!(
            transaction,
            ApplyRuntimeTransaction::DelayedRestart(_)
        ));
        stopped
            .rollback_apply_runtime_transaction(transaction)
            .await
            .unwrap();
        assert!(fs::read_to_string(stopped_runtime)
            .unwrap()
            .contains("mode: rule"));
    }

    #[tokio::test]
    async fn unified_apply_uses_delayed_restart_when_privilege_mode_changes() {
        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("validator");
        fake_core(&sidecar, false);
        let launcher = fake_privileged_launcher(directory.path(), 0);
        let state = CoreState::new(
            directory.path().join("runtime-root"),
            sidecar,
            None,
            Some(launcher),
        );
        state.skip_health_check_for_test();
        let runtime = state.runtime_config_path();
        fs::create_dir_all(runtime.parent().unwrap()).unwrap();
        fs::write(&runtime, "mode: rule\n").unwrap();
        state.set_active_controller_for_test(7890, None, 1).await;

        let transaction = state
            .begin_apply_runtime_transaction(
                serde_json::json!({ "mode": "rule", "tun": { "enable": true } }),
                serde_json::json!({ "mode": "rule" }),
            )
            .await
            .unwrap();

        assert!(matches!(
            transaction,
            ApplyRuntimeTransaction::DelayedRestart(_)
        ));
        assert_eq!(
            state.inner.lock().await.child_kind,
            Some(CoreChildKind::PrivilegedLease)
        );
        state.commit_apply_runtime_transaction(transaction).await;
        state.stop().await.unwrap();
    }

    #[tokio::test]
    async fn unified_apply_holds_one_operation_lock_through_routing_and_commit() {
        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("validator");
        fake_core(&sidecar, false);
        let state = CoreState::for_test(directory.path().join("runtime-root"), sidecar);
        let runtime = state.runtime_config_path();
        fs::create_dir_all(runtime.parent().unwrap()).unwrap();
        fs::write(&runtime, "mode: rule\n").unwrap();
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        state
            .pause_next_operation_for_test(Arc::clone(&barrier))
            .await;

        let applying = state.clone();
        let apply = tokio::spawn(async move {
            applying
                .begin_apply_runtime_transaction(
                    serde_json::json!({ "mode": "global" }),
                    serde_json::json!({ "mode": "rule" }),
                )
                .await
        });
        barrier.wait().await;
        let stopping = state.clone();
        let stop = tokio::spawn(async move { stopping.stop_operation().await });
        let transaction = apply.await.unwrap().unwrap();
        sleep(Duration::from_millis(50)).await;
        assert!(
            !stop.is_finished(),
            "lifecycle operation entered between apply routing and commit"
        );

        state.commit_apply_runtime_transaction(transaction).await;
        assert_eq!(stop.await.unwrap().unwrap().status, CoreStatus::Stopped);
    }

    #[tokio::test]
    async fn failed_start_after_candidate_validation_restores_the_previous_runtime() {
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("exiting-mihomo");
        fs::write(
            &sidecar,
            "#!/bin/sh\n[ \"$1\" = \"-t\" ] && exit 0\nexit 0\n",
        )
        .unwrap();
        let mut permissions = fs::metadata(&sidecar).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&sidecar, permissions).unwrap();
        let config = ConfigState::new(directory.path().join("source"));
        let state = CoreState::for_test(directory.path().join("runtime"), sidecar);
        fs::create_dir_all(state.runtime_config_path().parent().unwrap()).unwrap();
        fs::write(state.runtime_config_path(), "mode: direct\n").unwrap();
        state.skip_health_check_for_test();
        state.delay_health_commit_for_test();

        assert!(state.start(&config).await.is_err());
        assert_eq!(
            fs::read_to_string(state.runtime_config_path()).unwrap(),
            "mode: direct\n"
        );
        assert_eq!(state.snapshot().await.unwrap().status, CoreStatus::Failed);
    }

    #[tokio::test]
    async fn same_port_restart_resource_ready_events_are_not_deduplicated_by_snapshots() {
        let directory = tempfile::tempdir().unwrap();
        let state = CoreState::for_test(
            directory.path().to_path_buf(),
            directory.path().join("mihomo"),
        );
        state.set_running_controller_for_test(43210).await;
        let before = state.snapshot_for_test().await.unwrap();
        let mut events = state.subscribe_resource_events_for_test();

        state.publish_resource_event(true);
        state.publish_resource_event(true);

        assert!(events.recv().await.unwrap());
        assert!(events.recv().await.unwrap());
        assert_eq!(before, state.snapshot_for_test().await.unwrap());
    }

    #[tokio::test]
    async fn stopping_the_core_invalidates_controller_resources() {
        let directory = tempfile::tempdir().unwrap();
        let state = CoreState::for_test(
            directory.path().to_path_buf(),
            directory.path().join("mihomo"),
        );
        state.set_running_controller_for_test(43210).await;
        let mut events = state.subscribe_resource_events_for_test();

        state.stop_operation().await.unwrap();

        assert!(!events.recv().await.unwrap());
    }

    #[tokio::test]
    async fn failed_core_start_invalidates_controller_resources() {
        let directory = tempfile::tempdir().unwrap();
        let config_root = directory.path().join("source");
        fs::create_dir_all(config_root.join("config")).unwrap();
        fs::write(config_root.join("config/mihomo.yaml"), "mode: [invalid").unwrap();
        let config = ConfigState::new(config_root);
        let state = CoreState::for_test(
            directory.path().join("runtime"),
            directory.path().join("mihomo"),
        );
        let mut events = state.subscribe_resource_events_for_test();

        assert!(state.start_operation(&config).await.is_err());

        assert!(!events.recv().await.unwrap());
    }

    #[test]
    fn rejects_untrusted_binary_even_with_expected_bundle_name() {
        let dir = tempfile::tempdir_in("/private/tmp").unwrap();
        let macos = dir.path().join("MacOS");
        fs::create_dir_all(&macos).unwrap();
        fake_core(&macos.join("mihomo"), false);
        assert!(
            crate::tun::paths::verified_sidecar(&dir.path().join("Resources"))
                .unwrap_err()
                .contains("SHA-256")
        );
    }

    #[tokio::test]
    async fn starts_once_with_a_generated_loopback_config_and_never_mutates_source_config() {
        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("fake-mihomo");
        fake_core(&sidecar, false);
        let config = ConfigState::new(directory.path().join("source"));
        let state = CoreState::for_test(directory.path().join("runtime-root"), sidecar.clone());

        state.start(&config).await.unwrap();
        let running = state.snapshot().await.unwrap();
        state.start(&config).await.unwrap();
        let generated = fs::read_to_string(state.runtime_config_path()).unwrap();
        let source =
            fs::read_to_string(directory.path().join("source/config/mihomo.yaml")).unwrap();

        assert_eq!(running.status, CoreStatus::Running);
        assert_eq!(running.restart_count, 0);
        assert!(generated.contains("external-controller: 127.0.0.1:"));
        assert!(source.contains("external-controller: ''"));
        state.stop().await.unwrap();
        assert_eq!(state.snapshot().await.unwrap().status, CoreStatus::Stopped);
    }

    #[tokio::test]
    async fn running_core_binds_the_controller_secret_to_its_start_generation() {
        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("fake-mihomo");
        fake_core(&sidecar, false);
        let config_root = directory.path().join("source");
        fs::create_dir_all(config_root.join("config")).unwrap();
        fs::write(
            config_root.join("config/mihomo.yaml"),
            "secret: start-secret\n",
        )
        .unwrap();
        let config = ConfigState::new(config_root);
        let state = CoreState::for_test(directory.path().join("runtime-root"), sidecar);

        state.start(&config).await.unwrap();
        fs::write(
            state.runtime_config_path(),
            "secret: replaced-after-start\n",
        )
        .unwrap();
        let controller = state.active_controller().await.unwrap();

        assert_eq!(controller.secret.as_deref(), Some("start-secret"));
        assert_eq!(controller.generation, 1);
        state.stop().await.unwrap();
    }

    #[tokio::test]
    async fn records_unexpected_exit_without_retrying_forever() {
        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("fake-mihomo");
        fake_core(&sidecar, true);
        let config = ConfigState::new(directory.path().join("source"));
        let state = CoreState::for_test(directory.path().join("runtime-root"), sidecar);

        for expected_count in 1..=3 {
            state.start(&config).await.unwrap();
            let expected_status = if expected_count == 3 {
                CoreStatus::Failed
            } else {
                CoreStatus::RestartPending
            };
            let snapshot = timeout(Duration::from_secs(2), async {
                loop {
                    let snapshot = state.snapshot().await.unwrap();
                    if snapshot.restart_count == expected_count
                        && snapshot.status == expected_status
                    {
                        break snapshot;
                    }
                    sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("unexpected exit was not observed before the bounded deadline");
            assert_eq!(snapshot.restart_count, expected_count);
            assert_eq!(snapshot.status, expected_status);
        }
        assert!(state.start(&config).await.is_err());
    }

    #[tokio::test]
    async fn unexpected_exit_is_observable_without_polling_a_command() {
        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("fake-mihomo");
        fake_core(&sidecar, true);
        let config = ConfigState::new(directory.path().join("source"));
        let state = CoreState::for_test(directory.path().join("runtime-root"), sidecar);
        let mut events = state.subscribe_for_test();

        state.start(&config).await.unwrap();
        let snapshot = tokio::time::timeout(Duration::from_secs(2), events.recv())
            .await
            .expect("core monitor did not publish an exit transition")
            .unwrap();

        assert_eq!(snapshot.status, CoreStatus::RestartPending);
        assert_eq!(snapshot.restart_count, 1);
    }

    #[tokio::test]
    async fn unexpected_exit_invalidates_controller_resources() {
        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("fake-mihomo");
        fake_core(&sidecar, true);
        let config = ConfigState::new(directory.path().join("source"));
        let state = CoreState::for_test(directory.path().join("runtime-root"), sidecar);
        let mut events = state.subscribe_resource_events_for_test();

        state.start(&config).await.unwrap();
        let mut shutdown = state.subscribe_controller_shutdown_for_test();
        let mut streams = state.subscribe_controller_stream_events_for_test();

        assert!(!tokio::time::timeout(Duration::from_secs(2), events.recv())
            .await
            .expect("core monitor did not publish a resource invalidation")
            .unwrap());
        tokio::time::timeout(Duration::from_secs(1), shutdown.recv())
            .await
            .expect("core monitor did not cancel controller streams")
            .unwrap();

        let mut cleared = std::collections::HashSet::new();
        while cleared.len() < 4 {
            let event = tokio::time::timeout(Duration::from_secs(1), streams.recv())
                .await
                .expect("core monitor did not clear controller stream payloads")
                .unwrap();
            if event.payload.is_null() {
                cleared.insert(event.event);
            }
        }
        assert_eq!(
            cleared,
            std::collections::HashSet::from([
                "mihomo://traffic",
                "mihomo://memory",
                "mihomo://logs",
                "mihomo://connections",
            ])
        );
        assert!(state.active_controller().await.is_err());
    }

    #[tokio::test]
    async fn synchronous_restart_after_an_exit_publishes_the_pending_transition_once() {
        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("fake-mihomo");
        fake_core(&sidecar, true);
        let config = ConfigState::new(directory.path().join("source"));
        let state = CoreState::for_test(directory.path().join("runtime-root"), sidecar);
        let mut events = state.subscribe_for_test();

        state.start(&config).await.unwrap();
        sleep(Duration::from_millis(600)).await;
        state.start(&config).await.unwrap();

        let pending = tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                let snapshot = events.recv().await.unwrap();
                if snapshot.status == CoreStatus::RestartPending {
                    return snapshot;
                }
            }
        })
        .await
        .expect("synchronous start did not publish the consumed exit transition");

        assert_eq!(pending.restart_count, 1);
        state.stop().await.unwrap();
    }

    #[tokio::test]
    async fn concurrent_lifecycle_operations_return_and_publish_their_serialized_final_states() {
        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("fake-mihomo");
        long_running_core(&sidecar);
        let config = std::sync::Arc::new(ConfigState::new(directory.path().join("source")));
        let state = CoreState::for_test(directory.path().join("runtime-root"), sidecar);
        state.skip_health_check_for_test();
        let mut events = state.subscribe_for_test();
        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
        state
            .pause_next_operation_for_test(std::sync::Arc::clone(&barrier))
            .await;

        let start_state = state.clone();
        let start_config = std::sync::Arc::clone(&config);
        let start = tokio::spawn(async move { start_state.start_operation(&start_config).await });
        barrier.wait().await;

        let stop_state = state.clone();
        let stop = tokio::spawn(async move { stop_state.stop_operation().await });
        let start_snapshot = start.await.unwrap().unwrap();
        let stop_snapshot = stop.await.unwrap().unwrap();

        assert_eq!(start_snapshot.status, CoreStatus::Running);
        assert_eq!(stop_snapshot.status, CoreStatus::Stopped);
        assert_eq!(state.raw_snapshot().await.status, CoreStatus::Stopped);
        assert_eq!(events.recv().await.unwrap().status, CoreStatus::Running);
        assert_eq!(events.recv().await.unwrap().status, CoreStatus::Stopping);
        assert_eq!(events.recv().await.unwrap().status, CoreStatus::Stopped);
    }

    #[tokio::test]
    async fn queued_stop_remains_final_when_restart_is_validating_its_candidate() {
        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("fake-mihomo");
        fake_core(&sidecar, false);
        let config = ConfigState::new(directory.path().join("source"));
        let state = CoreState::for_test(directory.path().join("runtime-root"), sidecar);
        state.start_operation(&config).await.unwrap();

        let reached = std::sync::Arc::new(tokio::sync::Barrier::new(2));
        let resume = std::sync::Arc::new(tokio::sync::Notify::new());
        state
            .pause_restart_validation_for_test(
                std::sync::Arc::clone(&reached),
                std::sync::Arc::clone(&resume),
            )
            .await;
        let restarting = state.clone();
        let restart = tokio::spawn(async move {
            restarting
                .restart_operation_with_runtime_config(serde_json::json!({ "mode": "global" }))
                .await
        });
        reached.wait().await;

        let stopping = state.clone();
        let stop = tokio::spawn(async move { stopping.stop_operation().await });
        tokio::task::yield_now().await;
        assert!(
            !stop.is_finished(),
            "stop bypassed the restart operation lock"
        );

        resume.notify_one();
        assert_eq!(restart.await.unwrap().unwrap().status, CoreStatus::Running);
        assert_eq!(stop.await.unwrap().unwrap().status, CoreStatus::Stopped);
        assert_eq!(state.raw_snapshot().await.status, CoreStatus::Stopped);
    }

    #[tokio::test]
    async fn delayed_restart_holds_operation_lock_until_commit() {
        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("fake-mihomo");
        fake_core(&sidecar, false);
        let state = CoreState::for_test(directory.path().join("runtime-root"), sidecar);
        let previous = serde_json::json!({ "mode": "rule" });
        state.start_with_config(previous.clone()).await.unwrap();

        let transaction = state
            .begin_delayed_restart_transaction(serde_json::json!({ "mode": "global" }), previous)
            .await
            .unwrap();
        assert_eq!(state.runtime_config().unwrap()["mode"], "global");
        let stopping = state.clone();
        let stop = tokio::spawn(async move { stopping.stop_operation().await });
        sleep(Duration::from_millis(50)).await;
        assert!(
            !stop.is_finished(),
            "commit released the operation lock early"
        );

        state.commit_delayed_restart_transaction(transaction);

        assert_eq!(stop.await.unwrap().unwrap().status, CoreStatus::Stopped);
    }

    #[tokio::test]
    async fn delayed_restart_commit_keeps_candidate_runtime_running() {
        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("fake-mihomo");
        fake_core(&sidecar, false);
        let state = CoreState::for_test(directory.path().join("runtime-root"), sidecar);
        let previous = serde_json::json!({ "mode": "rule" });
        state.start_with_config(previous.clone()).await.unwrap();
        let generation = state.inner.lock().await.generation;

        let transaction = state
            .begin_delayed_restart_transaction(serde_json::json!({ "mode": "global" }), previous)
            .await
            .unwrap();
        state.commit_delayed_restart_transaction(transaction);

        assert_eq!(state.raw_snapshot().await.status, CoreStatus::Running);
        assert_eq!(state.runtime_config().unwrap()["mode"], "global");
        assert!(state.inner.lock().await.generation > generation);
        state.stop().await.unwrap();
    }

    #[tokio::test]
    async fn delayed_restart_rolls_back_after_simulated_cas_conflict() {
        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("fake-mihomo");
        fake_core(&sidecar, false);
        let state = CoreState::for_test(directory.path().join("runtime-root"), sidecar);
        let previous = serde_json::json!({ "mode": "rule" });
        state.start_with_config(previous.clone()).await.unwrap();
        let transaction = state
            .begin_delayed_restart_transaction(serde_json::json!({ "mode": "global" }), previous)
            .await
            .unwrap();

        // A higher layer would reach this branch when its config CAS returns a conflict.
        let snapshot = state
            .rollback_delayed_restart_transaction(transaction)
            .await
            .unwrap();

        assert_eq!(snapshot.status, CoreStatus::Running);
        assert_eq!(state.runtime_config().unwrap()["mode"], "rule");
        assert_eq!(
            state.inner.lock().await.child_kind,
            Some(CoreChildKind::Direct)
        );
        state.stop().await.unwrap();
    }

    #[tokio::test]
    async fn delayed_restart_rollback_continues_after_its_waiter_is_aborted() {
        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("fake-mihomo");
        fake_core(&sidecar, false);
        let state = CoreState::for_test(directory.path().join("runtime-root"), sidecar);
        let previous = serde_json::json!({ "mode": "rule" });
        state.start_with_config(previous.clone()).await.unwrap();
        let transaction = state
            .begin_delayed_restart_transaction(serde_json::json!({ "mode": "global" }), previous)
            .await
            .unwrap();
        let reached = Arc::new(tokio::sync::Barrier::new(2));
        let resume = Arc::new(tokio::sync::Notify::new());
        state
            .pause_delayed_rollback_for_test(reached.clone(), resume.clone())
            .await;

        let rollback_state = state.clone();
        let waiter = tokio::spawn(async move {
            rollback_state
                .rollback_delayed_restart_transaction(transaction)
                .await
        });
        reached.wait().await;
        waiter.abort();
        assert!(waiter.await.unwrap_err().is_cancelled());
        resume.notify_one();

        let restored = timeout(Duration::from_secs(5), async {
            loop {
                if state.raw_snapshot().await.status == CoreStatus::Running
                    && state.runtime_config().unwrap()["mode"] == "rule"
                {
                    break;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        if restored.is_err() {
            panic!(
                "detached rollback did not restore the previous runtime: snapshot={:?}, runtime={:?}",
                state.raw_snapshot().await,
                state.runtime_config()
            );
        }
        assert_eq!(
            state.inner.lock().await.child_kind,
            Some(CoreChildKind::Direct)
        );
        state.stop().await.unwrap();
    }

    #[tokio::test]
    async fn delayed_restart_rollback_failure_is_typed_uncertain() {
        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("fake-mihomo");
        fake_core(&sidecar, false);
        let state = CoreState::for_test(directory.path().join("runtime-root"), sidecar.clone());
        let previous = serde_json::json!({ "mode": "rule" });
        state.start_with_config(previous.clone()).await.unwrap();
        let transaction = state
            .begin_delayed_restart_transaction(serde_json::json!({ "mode": "global" }), previous)
            .await
            .unwrap();
        fs::write(
            &sidecar,
            "#!/bin/sh\nif [ \"$1\" = \"-t\" ]; then exit 0; fi\nexit 9\n",
        )
        .unwrap();
        fs::set_permissions(&sidecar, fs::Permissions::from_mode(0o755)).unwrap();

        let error = state
            .rollback_delayed_restart_transaction(transaction)
            .await
            .unwrap_err();

        assert!(error.uncertain);
        assert!(error.message.contains("effective state is uncertain"));
        assert_eq!(error.snapshot.status, CoreStatus::Failed);
    }

    #[tokio::test]
    async fn delayed_restart_preserves_previously_stopped_mode() {
        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("fake-mihomo");
        fake_core(&sidecar, false);
        let state = CoreState::for_test(directory.path().join("runtime-root"), sidecar);
        let runtime_path = state.runtime_config_path();
        fs::create_dir_all(runtime_path.parent().unwrap()).unwrap();
        fs::write(&runtime_path, "mode: rule\n").unwrap();

        let transaction = state
            .begin_delayed_restart_transaction(
                serde_json::json!({ "mode": "global" }),
                serde_json::json!({ "mode": "rule" }),
            )
            .await
            .unwrap();
        assert_eq!(state.raw_snapshot().await.status, CoreStatus::Stopped);
        assert_eq!(state.runtime_config().unwrap()["mode"], "global");

        let snapshot = state
            .rollback_delayed_restart_transaction(transaction)
            .await
            .unwrap();
        assert_eq!(snapshot.status, CoreStatus::Stopped);
        assert_eq!(fs::read_to_string(runtime_path).unwrap(), "mode: rule\n");
    }

    #[tokio::test]
    async fn delayed_restart_begin_failure_restores_previous_running_runtime() {
        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("fake-mihomo");
        fake_core_rejecting_global_runtime(&sidecar);
        let state = CoreState::for_test(directory.path().join("runtime-root"), sidecar);
        let previous = serde_json::json!({ "mode": "rule" });
        state.start_with_config(previous.clone()).await.unwrap();

        let error = state
            .begin_delayed_restart_transaction(serde_json::json!({ "mode": "global" }), previous)
            .await
            .unwrap_err();

        assert!(matches!(error, DelayedRestartBeginError::Restored { .. }));
        assert_eq!(state.raw_snapshot().await.status, CoreStatus::Running);
        assert_eq!(state.runtime_config().unwrap()["mode"], "rule");
        state.stop().await.unwrap();
    }

    #[tokio::test]
    async fn delayed_restart_preserves_typed_permission_denied_cause_after_restore() {
        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("validator");
        fake_core(&sidecar, false);
        let launcher = fake_rejecting_privileged_launcher(
            directory.path(),
            LeaseFailureKind::PermissionDenied,
            1,
        );
        let state = CoreState::new(
            directory.path().join("runtime-root"),
            sidecar,
            None,
            Some(launcher),
        );
        let previous = serde_json::json!({ "mode": "rule" });
        state.start_with_config(previous.clone()).await.unwrap();

        let error = state
            .begin_delayed_restart_transaction(
                serde_json::json!({ "tun": { "enable": true } }),
                previous,
            )
            .await
            .unwrap_err();

        assert!(matches!(
            error,
            DelayedRestartBeginError::Restored {
                lease_failure: Some(LeaseFailureKind::PermissionDenied),
                ..
            }
        ));
        assert_eq!(state.raw_snapshot().await.status, CoreStatus::Running);
        assert_eq!(
            state.inner.lock().await.child_kind,
            Some(CoreChildKind::Direct)
        );
        state.stop().await.unwrap();
    }

    #[tokio::test]
    async fn delayed_restart_never_restores_while_candidate_cleanup_is_uncertain() {
        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("validator");
        fake_core(&sidecar, false);
        let launcher = fake_failing_privileged_launcher(directory.path());
        let state = CoreState::new(
            directory.path().join("runtime-root"),
            sidecar,
            None,
            Some(launcher.clone()),
        );
        let previous = serde_json::json!({ "mode": "rule" });
        state.start_with_config(previous.clone()).await.unwrap();
        state.force_health_failures_for_test(1);

        let error = state
            .begin_delayed_restart_transaction(
                serde_json::json!({ "tun": { "enable": true } }),
                previous,
            )
            .await
            .unwrap_err();

        assert!(matches!(error, DelayedRestartBeginError::Uncertain { .. }));
        assert_eq!(launcher.payloads.lock().unwrap().len(), 1);
        assert_eq!(state.raw_snapshot().await.status, CoreStatus::Failed);
        assert_ne!(
            state.inner.lock().await.child_kind,
            Some(CoreChildKind::Direct)
        );
    }

    #[tokio::test]
    async fn timed_out_validation_reaps_its_child_without_blocking_state_reads() {
        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("hanging-validator");
        hanging_validator(&sidecar);
        let config = std::sync::Arc::new(ConfigState::new(directory.path().join("source")));
        let state = CoreState::for_test(directory.path().join("runtime-root"), sidecar.clone());
        let starting = state.clone();
        let config_for_start = std::sync::Arc::clone(&config);
        let start = tokio::spawn(async move { starting.start(&config_for_start).await });

        sleep(Duration::from_millis(50)).await;
        let snapshot = tokio::time::timeout(Duration::from_millis(100), state.raw_snapshot())
            .await
            .expect("state read was blocked by validator wait");
        assert_eq!(snapshot.status, CoreStatus::Starting);
        assert!(start.await.unwrap().unwrap_err().contains("timed out"));
        assert_eq!(state.raw_snapshot().await.status, CoreStatus::Failed);
        let descendant = fs::read_to_string(format!("{}.descendant", sidecar.display()))
            .unwrap()
            .trim()
            .parse::<i32>()
            .unwrap();
        for _ in 0..20 {
            if unsafe { libc::kill(descendant, 0) } == -1
                && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
            {
                return;
            }
            sleep(Duration::from_millis(25)).await;
        }
        panic!("validator descendant {descendant} survived process-group cleanup");
    }

    #[tokio::test]
    async fn exit_after_health_consumes_all_bounded_start_attempts_before_failing() {
        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("exit-after-health");
        exits_immediately_after_health(&sidecar);
        let config = ConfigState::new(directory.path().join("source"));
        let state = CoreState::for_test(directory.path().join("runtime-root"), sidecar.clone());
        state.delay_health_commit_for_test();

        assert!(state.start(&config).await.is_err());
        assert_eq!(state.raw_snapshot().await.status, CoreStatus::Failed);
        assert_eq!(
            fs::read_to_string(format!("{}.count", sidecar.display()))
                .unwrap()
                .trim(),
            "3"
        );
    }

    #[tokio::test]
    async fn failed_config_read_transitions_the_core_to_failed() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source");
        fs::create_dir_all(source.join("config")).unwrap();
        fs::write(source.join("config/mihomo.yaml"), "mode: [invalid").unwrap();
        let config = ConfigState::new(source);
        let state = CoreState::for_test(
            directory.path().join("runtime-root"),
            directory.path().join("missing-sidecar"),
        );

        assert!(state.start(&config).await.is_err());
        assert_eq!(state.snapshot().await.unwrap().status, CoreStatus::Failed);
    }

    struct FakePrivilegedLauncher {
        script: std::path::PathBuf,
        marker: std::path::PathBuf,
        payloads: std::sync::Mutex<Vec<String>>,
        reload_payloads: std::sync::Mutex<Vec<String>>,
        reload_failures: std::sync::Mutex<std::collections::VecDeque<SupervisorReloadError>>,
        reload_pause: tokio::sync::Mutex<Option<TestPause>>,
        runtime_revision: AtomicU64,
        launch_failure: std::sync::Mutex<Option<LeaseFailureKind>>,
        launch_failures_remaining: AtomicUsize,
    }

    impl PrivilegedCoreLauncher for FakePrivilegedLauncher {
        fn spawn<'a>(&'a self, config: String) -> PrivilegedLaunchFuture<'a> {
            Box::pin(async move {
                self.payloads.lock().unwrap().push(config);
                if consume_failure(&self.launch_failures_remaining) {
                    let failure = self
                        .launch_failure
                        .lock()
                        .unwrap()
                        .expect("test launch failure kind");
                    return Err(PrivilegedLaunchError::from_lease_failure(
                        failure,
                        format!("TUN lease {} before readiness", failure.label()),
                    ));
                }
                let _ = fs::remove_file(&self.marker);
                let mut child = core_command(&self.script)
                    .arg(&self.marker)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .kill_on_drop(true)
                    .spawn()
                    .map_err(|error| PrivilegedLaunchError::from(error.to_string()))?;
                for _ in 0..100 {
                    if self.marker.is_file() {
                        self.runtime_revision.store(1, Ordering::SeqCst);
                        return Ok(child);
                    }
                    if let Some(status) = child
                        .try_wait()
                        .map_err(|error| PrivilegedLaunchError::from(error.to_string()))?
                    {
                        return Err(format!("fake lease exited before ready: {status}").into());
                    }
                    sleep(Duration::from_millis(5)).await;
                }
                Err(PrivilegedLaunchError::from(
                    "fake lease did not become ready",
                ))
            })
        }

        fn reload<'a>(&'a self, config: String) -> PrivilegedReloadFuture<'a> {
            Box::pin(async move {
                self.reload_payloads.lock().unwrap().push(config);
                if let Some(pause) = self.reload_pause.lock().await.take() {
                    pause.reached.wait().await;
                    pause.resume.notified().await;
                }
                if let Some(error) = self.reload_failures.lock().unwrap().pop_front() {
                    return Err(error);
                }
                Ok(self.runtime_revision.fetch_add(1, Ordering::SeqCst) + 1)
            })
        }
    }

    fn fake_privileged_launcher(
        root: &Path,
        cleanup_delay_seconds: u32,
    ) -> std::sync::Arc<FakePrivilegedLauncher> {
        let script = root.join("fake-lease");
        let marker = root.join("lease-ready");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\nmarker=\"$1\"\ntrap 'sleep {cleanup_delay_seconds}; exit 0' TERM INT\ntouch \"$marker\"\nwhile :; do sleep 0.05; done\n"
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        std::sync::Arc::new(FakePrivilegedLauncher {
            script,
            marker,
            payloads: std::sync::Mutex::new(Vec::new()),
            reload_payloads: std::sync::Mutex::new(Vec::new()),
            reload_failures: std::sync::Mutex::new(std::collections::VecDeque::new()),
            reload_pause: tokio::sync::Mutex::new(None),
            runtime_revision: AtomicU64::new(1),
            launch_failure: std::sync::Mutex::new(None),
            launch_failures_remaining: AtomicUsize::new(0),
        })
    }

    fn fake_failing_privileged_launcher(root: &Path) -> Arc<FakePrivilegedLauncher> {
        let script = root.join("fake-failing-lease");
        let marker = root.join("failing-lease-ready");
        fs::write(
            &script,
            "#!/bin/sh\nmarker=\"$1\"\ntrap 'exit 7' TERM INT\ntouch \"$marker\"\nwhile :; do sleep 0.05; done\n",
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        Arc::new(FakePrivilegedLauncher {
            script,
            marker,
            payloads: std::sync::Mutex::new(Vec::new()),
            reload_payloads: std::sync::Mutex::new(Vec::new()),
            reload_failures: std::sync::Mutex::new(std::collections::VecDeque::new()),
            reload_pause: tokio::sync::Mutex::new(None),
            runtime_revision: AtomicU64::new(1),
            launch_failure: std::sync::Mutex::new(None),
            launch_failures_remaining: AtomicUsize::new(0),
        })
    }

    fn fake_typed_exit_privileged_launcher(root: &Path) -> Arc<FakePrivilegedLauncher> {
        let script = root.join("fake-typed-exit-lease");
        let marker = root.join("typed-exit-lease-ready");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\nmarker=\"$1\"\ntouch \"$marker\"\nsleep 0.2\nexit {}\n",
                LeaseFailureKind::PermissionDenied.exit_code()
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        Arc::new(FakePrivilegedLauncher {
            script,
            marker,
            payloads: std::sync::Mutex::new(Vec::new()),
            reload_payloads: std::sync::Mutex::new(Vec::new()),
            reload_failures: std::sync::Mutex::new(std::collections::VecDeque::new()),
            reload_pause: tokio::sync::Mutex::new(None),
            runtime_revision: AtomicU64::new(1),
            launch_failure: std::sync::Mutex::new(None),
            launch_failures_remaining: AtomicUsize::new(0),
        })
    }

    fn fake_rejecting_privileged_launcher(
        root: &Path,
        failure: LeaseFailureKind,
        failures: usize,
    ) -> Arc<FakePrivilegedLauncher> {
        let launcher = fake_privileged_launcher(root, 0);
        *launcher.launch_failure.lock().unwrap() = Some(failure);
        launcher
            .launch_failures_remaining
            .store(failures, Ordering::SeqCst);
        launcher
    }

    #[tokio::test]
    async fn tun_launch_keeps_generation_secret_out_of_user_runtime_and_waits_for_reap_ack() {
        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("validator");
        fake_core(&sidecar, false);
        let launcher = fake_privileged_launcher(directory.path(), 1);
        let state = CoreState::new(
            directory.path().join("runtime-root"),
            sidecar,
            None,
            Some(launcher.clone()),
        );
        state.skip_health_check_for_test();
        state
            .start_with_config(serde_json::json!({ "tun": { "enable": true } }))
            .await
            .unwrap();

        let payload = launcher.payloads.lock().unwrap()[0].clone();
        let payload: Value = serde_yaml::from_str(&payload).unwrap();
        let secret = payload["secret"].as_str().unwrap();
        assert_eq!(secret.len(), 64);
        assert!(secret.bytes().all(|byte| byte.is_ascii_hexdigit()));
        let user_runtime = fs::read_to_string(state.runtime_config_path()).unwrap();
        assert!(!user_runtime.contains(secret));
        assert_eq!(
            state.active_controller().await.unwrap().secret.as_deref(),
            Some(secret)
        );

        let stopping = state.clone();
        let stop = tokio::spawn(async move { stopping.stop().await });
        sleep(Duration::from_millis(600)).await;
        assert!(
            !stop.is_finished(),
            "stop returned before the lease reap acknowledgement"
        );
        assert_eq!(state.raw_snapshot().await.status, CoreStatus::Stopping);
        assert!(state.active_controller().await.is_err());
        stop.await.unwrap().unwrap();
        assert_eq!(state.raw_snapshot().await.status, CoreStatus::Stopped);
    }

    #[tokio::test]
    async fn tun_retries_rotate_the_generation_secret_for_every_attempt() {
        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("validator");
        fake_core(&sidecar, false);
        let launcher = fake_privileged_launcher(directory.path(), 0);
        let state = CoreState::new(
            directory.path().join("runtime-root"),
            sidecar,
            None,
            Some(launcher.clone()),
        );
        state.skip_health_check_for_test();
        state.force_health_failures_for_test(START_ATTEMPTS - 1);

        state
            .start_with_config(serde_json::json!({ "tun": { "enable": true } }))
            .await
            .unwrap();

        let secrets = launcher
            .payloads
            .lock()
            .unwrap()
            .iter()
            .map(|payload| {
                serde_yaml::from_str::<Value>(payload).unwrap()["secret"]
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect::<Vec<_>>();
        assert_eq!(secrets.len(), START_ATTEMPTS);
        assert_eq!(
            secrets
                .iter()
                .collect::<std::collections::HashSet<_>>()
                .len(),
            START_ATTEMPTS
        );
        assert_eq!(
            state.active_controller().await.unwrap().secret.as_ref(),
            secrets.last()
        );
        state.stop().await.unwrap();
    }

    #[tokio::test]
    async fn endpoint_unavailable_retries_with_fresh_port_and_secret() {
        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("validator");
        fake_core(&sidecar, false);
        let launcher = fake_rejecting_privileged_launcher(
            directory.path(),
            LeaseFailureKind::EndpointUnavailable,
            START_ATTEMPTS - 1,
        );
        let state = CoreState::new(
            directory.path().join("runtime-root"),
            sidecar,
            None,
            Some(launcher.clone()),
        );
        state.skip_health_check_for_test();

        state
            .start_with_config(serde_json::json!({ "tun": { "enable": true } }))
            .await
            .unwrap();

        let payloads = launcher.payloads.lock().unwrap().clone();
        assert_eq!(payloads.len(), START_ATTEMPTS);
        let parsed = payloads
            .iter()
            .map(|payload| serde_yaml::from_str::<Value>(payload).unwrap())
            .collect::<Vec<_>>();
        let secrets = parsed
            .iter()
            .map(|payload| payload["secret"].as_str().unwrap())
            .collect::<std::collections::HashSet<_>>();
        let endpoints = parsed
            .iter()
            .map(|payload| payload["external-controller"].as_str().unwrap())
            .collect::<std::collections::HashSet<_>>();
        assert_eq!(secrets.len(), START_ATTEMPTS);
        assert_eq!(endpoints.len(), START_ATTEMPTS);
        drop(payloads);
        state.stop().await.unwrap();
    }

    #[tokio::test]
    async fn non_endpoint_privileged_launch_error_is_not_retried() {
        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("validator");
        fake_core(&sidecar, false);
        let launcher = fake_rejecting_privileged_launcher(
            directory.path(),
            LeaseFailureKind::PermissionDenied,
            START_ATTEMPTS,
        );
        let state = CoreState::new(
            directory.path().join("runtime-root"),
            sidecar,
            None,
            Some(launcher.clone()),
        );
        state.skip_health_check_for_test();

        let error = state
            .start_with_config(serde_json::json!({ "tun": { "enable": true } }))
            .await
            .unwrap_err();

        assert!(error.contains("PermissionDenied"));
        assert_eq!(launcher.payloads.lock().unwrap().len(), 1);
        assert_eq!(state.raw_snapshot().await.status, CoreStatus::Failed);
    }

    #[tokio::test]
    async fn privileged_restart_reaps_the_old_lease_and_rotates_generation_secret() {
        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("validator");
        fake_core(&sidecar, false);
        let launcher = fake_privileged_launcher(directory.path(), 0);
        let state = CoreState::new(
            directory.path().join("runtime-root"),
            sidecar,
            None,
            Some(launcher.clone()),
        );
        state.skip_health_check_for_test();
        state
            .start_with_config(serde_json::json!({ "tun": { "enable": true } }))
            .await
            .unwrap();
        let mut states = state.subscribe_for_test();

        let restarted = state
            .restart_operation_with_runtime_config(serde_json::json!({ "tun": { "enable": true } }))
            .await
            .unwrap();

        assert_eq!(restarted.status, CoreStatus::Running);
        assert_eq!(states.recv().await.unwrap().status, CoreStatus::Stopping);
        assert_eq!(states.recv().await.unwrap().status, CoreStatus::Stopped);
        assert_eq!(states.recv().await.unwrap().status, CoreStatus::Running);
        let secrets = launcher
            .payloads
            .lock()
            .unwrap()
            .iter()
            .map(|payload| {
                serde_yaml::from_str::<Value>(payload).unwrap()["secret"]
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect::<Vec<_>>();
        assert_eq!(secrets.len(), 2);
        assert_ne!(secrets[0], secrets[1]);
        assert_eq!(
            state.active_controller().await.unwrap().secret.as_ref(),
            secrets.last()
        );
        state.stop().await.unwrap();
    }

    #[tokio::test]
    async fn privileged_cleanup_failure_aborts_health_retry_immediately() {
        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("validator");
        fake_core(&sidecar, false);
        let launcher = fake_privileged_launcher(directory.path(), 5);
        let state = CoreState::new(
            directory.path().join("runtime-root"),
            sidecar,
            None,
            Some(launcher.clone()),
        );
        state.skip_health_check_for_test();
        state.force_health_failures_for_test(1);

        let error = state
            .start_with_config(serde_json::json!({ "tun": { "enable": true } }))
            .await
            .unwrap_err();

        assert!(error.contains("cleanup"));
        assert_eq!(launcher.payloads.lock().unwrap().len(), 1);
        assert_eq!(state.raw_snapshot().await.status, CoreStatus::Failed);
    }

    #[tokio::test]
    async fn running_privileged_lease_preserves_typed_exit_in_core_state() {
        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("validator");
        fake_core(&sidecar, false);
        let launcher = fake_typed_exit_privileged_launcher(directory.path());
        let state = CoreState::new(
            directory.path().join("runtime-root"),
            sidecar,
            None,
            Some(launcher),
        );
        state.skip_health_check_for_test();
        let mut states = state.subscribe_for_test();
        state
            .start_with_config(serde_json::json!({ "tun": { "enable": true } }))
            .await
            .unwrap();

        let snapshot = tokio::time::timeout(Duration::from_secs(2), states.recv())
            .await
            .expect("typed lease exit was not published")
            .unwrap();
        assert_eq!(snapshot.status, CoreStatus::RestartPending);
        assert!(snapshot.last_error.unwrap().contains("PermissionDenied"));
        assert!(state.active_controller().await.is_err());
    }

    #[tokio::test]
    async fn non_tun_launch_never_calls_the_privileged_launcher() {
        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("direct-core");
        long_running_core(&sidecar);
        let launcher = fake_privileged_launcher(directory.path(), 0);
        let state = CoreState::new(
            directory.path().join("runtime-root"),
            sidecar,
            None,
            Some(launcher.clone()),
        );
        state.skip_health_check_for_test();
        state
            .start_with_config(serde_json::json!({ "mode": "rule" }))
            .await
            .unwrap();
        assert!(launcher.payloads.lock().unwrap().is_empty());
        state.stop().await.unwrap();
    }

    #[tokio::test]
    async fn restart_cleanup_failure_publishes_failed_state_and_resource_invalidation() {
        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("validator");
        fake_core(&sidecar, false);
        let launcher = fake_failing_privileged_launcher(directory.path());
        let state = CoreState::new(
            directory.path().join("runtime-root"),
            sidecar,
            None,
            Some(launcher),
        );
        state.skip_health_check_for_test();
        state
            .start_with_config(serde_json::json!({ "tun": { "enable": true } }))
            .await
            .unwrap();
        let mut states = state.subscribe_for_test();
        let mut resources = state.subscribe_resource_events_for_test();

        let error = state
            .restart_operation_with_runtime_config(serde_json::json!({ "tun": { "enable": true } }))
            .await
            .unwrap_err();

        assert!(error.contains("not acknowledged"));
        assert_eq!(states.recv().await.unwrap().status, CoreStatus::Stopping);
        assert_eq!(states.recv().await.unwrap().status, CoreStatus::Failed);
        assert!(!resources.recv().await.unwrap());
        assert!(!resources.recv().await.unwrap());
        assert!(state.active_controller().await.is_err());
    }

    #[tokio::test]
    async fn queued_stop_follows_failed_restart_cleanup_with_serialized_events() {
        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("validator");
        fake_core(&sidecar, false);
        let launcher = fake_failing_privileged_launcher(directory.path());
        let state = CoreState::new(
            directory.path().join("runtime-root"),
            sidecar,
            None,
            Some(launcher),
        );
        state.skip_health_check_for_test();
        state
            .start_with_config(serde_json::json!({ "tun": { "enable": true } }))
            .await
            .unwrap();
        let reached = Arc::new(tokio::sync::Barrier::new(2));
        state
            .pause_next_operation_for_test(Arc::clone(&reached))
            .await;
        let mut states = state.subscribe_for_test();
        let mut resources = state.subscribe_resource_events_for_test();

        let restarting = state.clone();
        let restart = tokio::spawn(async move {
            restarting
                .restart_operation_with_runtime_config(
                    serde_json::json!({ "tun": { "enable": true } }),
                )
                .await
        });
        reached.wait().await;
        let stopping = state.clone();
        let stop = tokio::spawn(async move { stopping.stop_operation().await });

        assert!(restart.await.unwrap().is_err());
        assert_eq!(stop.await.unwrap().unwrap().status, CoreStatus::Stopped);
        assert_eq!(states.recv().await.unwrap().status, CoreStatus::Stopping);
        assert_eq!(states.recv().await.unwrap().status, CoreStatus::Failed);
        assert_eq!(states.recv().await.unwrap().status, CoreStatus::Stopping);
        assert_eq!(states.recv().await.unwrap().status, CoreStatus::Stopped);
        assert!(!resources.recv().await.unwrap());
        assert!(!resources.recv().await.unwrap());
        assert!(!resources.recv().await.unwrap());
        assert!(!resources.recv().await.unwrap());
    }

    #[tokio::test]
    async fn privileged_cleanup_timeout_is_failed_not_stopped() {
        let _guard = fake_core_test_lock().lock().await;
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("validator");
        fake_core(&sidecar, false);
        let launcher = fake_privileged_launcher(directory.path(), 5);
        let state = CoreState::new(
            directory.path().join("runtime-root"),
            sidecar,
            None,
            Some(launcher),
        );
        state.skip_health_check_for_test();
        state
            .start_with_config(serde_json::json!({ "tun": { "enable": true } }))
            .await
            .unwrap();
        let mut states = state.subscribe_for_test();
        let mut resources = state.subscribe_resource_events_for_test();

        let error = state.stop_operation().await.unwrap_err();
        assert!(error.contains("uncertain"));
        assert_eq!(state.raw_snapshot().await.status, CoreStatus::Failed);
        assert_eq!(states.recv().await.unwrap().status, CoreStatus::Stopping);
        assert_eq!(states.recv().await.unwrap().status, CoreStatus::Failed);
        assert!(!resources.recv().await.unwrap());
        assert!(!resources.recv().await.unwrap());
        assert!(state.active_controller().await.is_err());
    }
}
