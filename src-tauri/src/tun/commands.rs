use super::authorization::AuthorizationError;
use super::dns::DnsOwnershipState;
use crate::power::SystemPowerEvent;
use crate::{
    config::{public_mihomo_config, ConfigState},
    core::{ApplyRuntimeBeginError, CoreSnapshot, CoreState, DelayedRestartBeginError},
    migration::LegacyMigrationState,
    profiles::ProfileState,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    future::Future,
    pin::Pin,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use tauri::{AppHandle, Emitter, Manager, State};
use tokio::sync::Mutex;

pub(crate) const REGISTERED_TUN_COMMANDS: [&str; 5] = [
    "get_tun_state",
    "authorize_tun_session",
    "set_tun_enabled",
    "apply_tun_settings",
    "recover_tun_on_webview_ready",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum TunAuthorizationState {
    NotAuthorized,
    Authorizing,
    Authorized,
    AuthorizationLost,
    Cancelled,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum TunTransitionPhase {
    Idle,
    Authorizing,
    Enabling,
    Disabling,
    ApplyingSettings,
    RecoveringStartup,
    RollingBack,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum TunRollbackStatus {
    NotAttempted,
    Succeeded,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TunCommandError {
    pub code: String,
    pub message: String,
    pub rollback_status: TunRollbackStatus,
    pub uncertain: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub core_snapshot: Option<Box<CoreSnapshot>>,
}

impl TunCommandError {
    fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            rollback_status: TunRollbackStatus::NotAttempted,
            uncertain: false,
            core_snapshot: None,
        }
    }

    fn transaction_unavailable(operation: &str) -> Self {
        Self::new(
            "transactionUnavailable",
            format!(
                "TUN {operation} is unavailable until the transactional configuration path is initialized"
            ),
        )
    }
}

impl std::fmt::Display for TunCommandError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TunState {
    pub desired_enabled: bool,
    pub effective_enabled: bool,
    pub authorization_state: TunAuthorizationState,
    pub transition_phase: TunTransitionPhase,
    pub last_error: Option<TunCommandError>,
}

impl TunState {
    fn initial(desired_enabled: bool) -> Self {
        Self {
            desired_enabled,
            effective_enabled: false,
            authorization_state: TunAuthorizationState::NotAuthorized,
            transition_phase: TunTransitionPhase::Idle,
            last_error: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TunStack {
    Gvisor,
    Mixed,
    System,
}

/// Renderer-controlled TUN settings. This deliberately has no escape hatch for
/// raw YAML, executable paths, process IDs, sockets, or filesystem paths.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TunSettings {
    pub stack: Option<TunStack>,
    pub auto_route: Option<bool>,
    pub auto_redirect: Option<bool>,
    pub auto_detect_interface: Option<bool>,
    pub dns_hijack: Option<Vec<String>>,
    pub device: Option<String>,
    pub mtu: Option<u32>,
    pub strict_route: Option<bool>,
    pub gso: Option<bool>,
    pub gso_max_size: Option<u32>,
    pub udp_timeout: Option<u32>,
    pub endpoint_independent_nat: Option<bool>,
    pub route_address_set: Option<Vec<String>>,
    pub route_exclude_address_set: Option<Vec<String>>,
    pub route_address: Option<Vec<String>>,
    pub route_exclude_address: Option<Vec<String>>,
    pub include_interface: Option<Vec<String>>,
    pub exclude_interface: Option<Vec<String>>,
    #[serde(rename = "autoSetDNS")]
    pub auto_set_dns: Option<bool>,
}

pub(crate) type TunAuthorizationFuture<'a> =
    Pin<Box<dyn Future<Output = Result<(), AuthorizationError>> + Send + 'a>>;
pub(crate) type TunAuthorizationStatusFuture<'a> = Pin<Box<dyn Future<Output = bool> + Send + 'a>>;

pub(crate) trait TunSessionAuthorizer: Send + Sync {
    fn authorize<'a>(&'a self) -> TunAuthorizationFuture<'a>;
    fn is_authorized<'a>(&'a self) -> TunAuthorizationStatusFuture<'a>;
}

/// Owns all renderer-facing TUN state. Mutating commands share `transition`, so
/// authorization and the later Task 3 transactions cannot overlap.
pub struct TunCommandState {
    snapshot: Mutex<TunState>,
    transition: Mutex<()>,
    authorizer: Arc<dyn TunSessionAuthorizer>,
    sleeping_was_running: Mutex<Option<bool>>,
    closing: AtomicBool,
}

impl TunCommandState {
    pub(crate) fn new(desired_enabled: bool, authorizer: Arc<dyn TunSessionAuthorizer>) -> Self {
        Self {
            snapshot: Mutex::new(TunState::initial(desired_enabled)),
            transition: Mutex::new(()),
            authorizer,
            sleeping_was_running: Mutex::new(None),
            closing: AtomicBool::new(false),
        }
    }

    pub(crate) fn begin_shutdown(&self) {
        self.closing.store(true, Ordering::SeqCst);
    }

    fn is_closing(&self) -> bool {
        self.closing.load(Ordering::SeqCst)
    }

    async fn snapshot(&self) -> TunState {
        let authorized = self.authorizer.is_authorized().await;
        {
            let mut snapshot = self.snapshot.lock().await;
            if snapshot.authorization_state != TunAuthorizationState::Authorizing && authorized {
                snapshot.authorization_state = TunAuthorizationState::Authorized;
                if snapshot
                    .last_error
                    .as_ref()
                    .is_some_and(|error| error.code == "authorizationLost")
                {
                    snapshot.last_error = None;
                }
            } else if snapshot.authorization_state == TunAuthorizationState::Authorized
                && !authorized
            {
                snapshot.authorization_state = TunAuthorizationState::AuthorizationLost;
                snapshot.last_error = Some(TunCommandError::new(
                    "authorizationLost",
                    "TUN administrator authorization session is no longer available",
                ));
            }
        }
        self.snapshot.lock().await.clone()
    }

    async fn authoritative_snapshot(
        &self,
        desired_enabled: bool,
        effective_enabled: bool,
    ) -> TunState {
        {
            let mut snapshot = self.snapshot.lock().await;
            snapshot.desired_enabled = desired_enabled;
            snapshot.effective_enabled = effective_enabled;
        }
        self.snapshot().await
    }

    async fn authorize_session(&self) -> Result<TunState, TunCommandError> {
        if self.is_closing() {
            return Err(TunCommandError::new(
                "shuttingDown",
                "application is shutting down",
            ));
        }
        let _transition = self.transition.lock().await;
        if self.is_closing() {
            return Err(TunCommandError::new(
                "shuttingDown",
                "application is shutting down",
            ));
        }
        {
            let mut snapshot = self.snapshot.lock().await;
            snapshot.authorization_state = TunAuthorizationState::Authorizing;
            snapshot.transition_phase = TunTransitionPhase::Authorizing;
            snapshot.last_error = None;
        }

        match self.authorizer.authorize().await {
            Ok(()) => {
                let mut snapshot = self.snapshot.lock().await;
                snapshot.authorization_state = TunAuthorizationState::Authorized;
                snapshot.transition_phase = TunTransitionPhase::Idle;
                snapshot.last_error = None;
                Ok(snapshot.clone())
            }
            Err(error) => {
                let command_error = authorization_command_error(error);
                let mut snapshot = self.snapshot.lock().await;
                snapshot.authorization_state = if command_error.code == "authorizationCancelled" {
                    TunAuthorizationState::Cancelled
                } else {
                    TunAuthorizationState::Failed
                };
                snapshot.transition_phase = TunTransitionPhase::Idle;
                snapshot.last_error = Some(command_error.clone());
                Err(command_error)
            }
        }
    }

    async fn unavailable(&self, operation: &str) -> Result<TunState, TunCommandError> {
        let _transition = self.transition.lock().await;
        let error = TunCommandError::transaction_unavailable(operation);
        self.snapshot.lock().await.last_error = Some(error.clone());
        Err(error)
    }

    async fn recover_on_webview_ready<F, H>(
        &self,
        migration: &LegacyMigrationState,
        config: &ConfigState,
        profiles: &ProfileState,
        core: &CoreState,
        mut publish: F,
        mut before_cas: H,
    ) -> Result<TunState, TunCommandError>
    where
        F: FnMut(Value) -> Result<(), String>,
        H: FnMut(&ConfigState, usize),
    {
        if self.is_closing() {
            return Err(TunCommandError::new(
                "shuttingDown",
                "application is shutting down",
            ));
        }
        let _transition = self.transition.lock().await;
        if self.is_closing() {
            return Err(TunCommandError::new(
                "shuttingDown",
                "application is shutting down",
            ));
        }
        self.set_transition_phase(TunTransitionPhase::RecoveringStartup)
            .await;

        if let Err(message) = migration.allow_runtime_initialization() {
            let code = if message.contains("migration_required") {
                "migrationRequired"
            } else {
                "migrationReadinessFailed"
            };
            let mut error = TunCommandError::new(code, message);
            error.core_snapshot = core.transaction_snapshot().await.ok().map(Box::new);
            return Err(self.finish_error_with_known_state(error).await);
        }

        let _profile_mutation = profiles.lock_mutations().await;
        if let Err(message) = profiles.recover_pending_transaction(config) {
            return Err(self
                .finish_error(
                    config,
                    core,
                    TunCommandError::new("profileRecoveryFailed", message),
                )
                .await);
        }

        let (mut controlled, revision) = match config.controlled_mihomo_config_with_revision() {
            Ok(snapshot) => snapshot,
            Err(message) => {
                return Err(self
                    .finish_error(
                        config,
                        core,
                        TunCommandError::new("configReadFailed", message),
                    )
                    .await)
            }
        };

        let mut desired_enabled = controlled_tun_enabled(&controlled);
        let effective_enabled = match core.tun_effective_enabled().await {
            Ok(effective) => effective,
            Err(message) => {
                return Err(self
                    .finish_error(
                        config,
                        core,
                        TunCommandError::new("coreStateReadFailed", message),
                    )
                    .await)
            }
        };
        {
            let mut snapshot = self.snapshot.lock().await;
            snapshot.desired_enabled = desired_enabled;
            snapshot.effective_enabled = effective_enabled;
        }
        let core_running = match core.is_running().await {
            Ok(running) => running,
            Err(message) => {
                return Err(self
                    .finish_error(
                        config,
                        core,
                        TunCommandError::new("coreStateReadFailed", message),
                    )
                    .await)
            }
        };
        if core_running && effective_enabled == desired_enabled {
            return Ok(self
                .finish_success(desired_enabled, effective_enabled)
                .await);
        }

        let mut terminal_error = None;
        if desired_enabled {
            if !self.authorizer.is_authorized().await {
                {
                    let mut snapshot = self.snapshot.lock().await;
                    snapshot.authorization_state = TunAuthorizationState::Authorizing;
                    snapshot.transition_phase = TunTransitionPhase::Authorizing;
                    snapshot.last_error = None;
                }
                if let Err(authorization_error) = self.authorizer.authorize().await {
                    let command_error = authorization_command_error(authorization_error);
                    {
                        let mut snapshot = self.snapshot.lock().await;
                        snapshot.authorization_state =
                            if command_error.code == "authorizationCancelled" {
                                TunAuthorizationState::Cancelled
                            } else {
                                TunAuthorizationState::Failed
                            };
                    }
                    if command_error.code != "authorizationCancelled" {
                        return Err(self.finish_error(config, core, command_error).await);
                    }
                    terminal_error = Some(command_error);
                } else {
                    self.snapshot.lock().await.authorization_state =
                        TunAuthorizationState::Authorized;
                }
            } else {
                self.snapshot.lock().await.authorization_state = TunAuthorizationState::Authorized;
            }
        }

        self.set_transition_phase(TunTransitionPhase::RecoveringStartup)
            .await;

        let mut publish_error = None;
        if terminal_error.is_some() {
            match commit_startup_tun_disabled(
                config,
                controlled,
                revision,
                &mut publish,
                &mut before_cas,
            ) {
                Ok((committed, event_error)) => {
                    controlled = committed;
                    desired_enabled = false;
                    publish_error = event_error;
                }
                Err(error) => return Err(self.finish_error(config, core, error).await),
            }
        }

        loop {
            let runtime = match profiles
                .selected_runtime_config_with_controlled(config, controlled.clone())
            {
                Ok(runtime) => runtime,
                Err(message) => {
                    return Err(self
                        .finish_error(
                            config,
                            core,
                            TunCommandError::new("runtimeGenerationFailed", message),
                        )
                        .await)
                }
            };
            match core.ensure_operation_with_runtime_config(runtime).await {
                Ok(_) => break,
                Err(_)
                    if desired_enabled
                        && core.last_lease_failure().await
                            == Some(crate::tun::lease::LeaseFailureKind::PermissionDenied) =>
                {
                    let mut permission_error = TunCommandError::new(
                        "permissionDenied",
                        "Mihomo could not create the TUN interface with administrator privileges",
                    );
                    permission_error.rollback_status = TunRollbackStatus::Succeeded;
                    terminal_error = Some(permission_error);
                    let (latest, latest_revision) =
                        match config.controlled_mihomo_config_with_revision() {
                            Ok(snapshot) => snapshot,
                            Err(config_error) => {
                                return Err(self
                                    .finish_error(
                                        config,
                                        core,
                                        TunCommandError::new("configReadFailed", config_error),
                                    )
                                    .await)
                            }
                        };
                    match commit_startup_tun_disabled(
                        config,
                        latest,
                        latest_revision,
                        &mut publish,
                        &mut before_cas,
                    ) {
                        Ok((committed, event_error)) => {
                            controlled = committed;
                            desired_enabled = false;
                            publish_error = event_error;
                        }
                        Err(error) => return Err(self.finish_error(config, core, error).await),
                    }
                }
                Err(message) => {
                    let code = if terminal_error.is_some() {
                        "startupDirectFallbackFailed"
                    } else {
                        "startupRecoveryFailed"
                    };
                    return Err(self
                        .finish_error(config, core, TunCommandError::new(code, message))
                        .await);
                }
            }
        }

        let effective_enabled = match core.tun_effective_enabled().await {
            Ok(effective) => effective,
            Err(message) => {
                return Err(self
                    .finish_error(
                        config,
                        core,
                        TunCommandError::new("coreStateReadFailed", message),
                    )
                    .await)
            }
        };
        if effective_enabled != desired_enabled {
            let mut error = TunCommandError::new(
                "startupStateMismatch",
                "Mihomo startup completed with a TUN mode different from the committed configuration",
            );
            error.uncertain = true;
            return Err(self.finish_error(config, core, error).await);
        }

        self.finish_success(desired_enabled, effective_enabled)
            .await;
        if let Some(mut error) = terminal_error {
            error.core_snapshot = core.transaction_snapshot().await.ok().map(Box::new);
            if let Some(publish_error) = publish_error {
                error.message = format!(
                    "{}; the disabled configuration event could not be published: {publish_error}",
                    error.message
                );
            }
            return Err(self.finish_error_with_known_state(error).await);
        }
        if let Some(message) = publish_error {
            return Err(self
                .finish_error_with_known_state(TunCommandError::new(
                    "committedButNotPublished",
                    format!(
                        "TUN startup state was committed, but the configuration event could not be published: {message}"
                    ),
                ))
                .await);
        }
        Ok(self.snapshot().await)
    }

    /// Reconcile the effective runtime after a macOS sleep/wake transition.
    /// Renderer mutations and power recovery share the same transition lock, so
    /// a wake cannot resurrect a stale privileged child over a concurrent toggle.
    pub(crate) async fn reconcile_after_power_event(
        &self,
        event: SystemPowerEvent,
        config: &ConfigState,
        profiles: &ProfileState,
        core: &CoreState,
    ) -> Result<TunState, TunCommandError> {
        let _transition = self.transition.lock().await;
        self.set_transition_phase(TunTransitionPhase::RecoveringStartup)
            .await;

        let controlled = config
            .controlled_mihomo_config_if_present()
            .map_err(|error| TunCommandError::new("configReadFailed", error))?;
        let Some(controlled) = controlled else {
            return Ok(self.finish_success(false, false).await);
        };
        let desired_enabled = controlled_tun_enabled(&controlled);
        {
            let mut snapshot = self.snapshot.lock().await;
            snapshot.desired_enabled = desired_enabled;
        }

        if matches!(event, SystemPowerEvent::WillSleep) {
            let running = core
                .is_running()
                .await
                .map_err(|error| TunCommandError::new("coreStateReadFailed", error))?;
            *self.sleeping_was_running.lock().await = Some(running);
        }

        let authorized = self.authorizer.is_authorized().await;
        if authorized {
            self.snapshot.lock().await.authorization_state = TunAuthorizationState::Authorized;
        } else if desired_enabled {
            let error = TunCommandError::new(
                "authorizationLost",
                "TUN administrator authorization session is no longer available after wake",
            );
            let mut snapshot = self.snapshot.lock().await;
            snapshot.authorization_state = TunAuthorizationState::AuthorizationLost;
            snapshot.transition_phase = TunTransitionPhase::Idle;
            snapshot.last_error = Some(error.clone());
            if matches!(event, SystemPowerEvent::WillSleep) {
                drop(snapshot);
                let effective = core.tun_effective_enabled().await.unwrap_or(false);
                let mut snapshot = self.snapshot.lock().await;
                snapshot.effective_enabled = effective;
                return Ok(snapshot.clone());
            }
            // Keep the persisted desired state true, but run a Direct child while
            // authorization is unavailable. This avoids claiming effective TUN.
        }

        if matches!(event, SystemPowerEvent::WillSleep) {
            let effective = core
                .tun_effective_enabled()
                .await
                .map_err(|error| TunCommandError::new("coreStateReadFailed", error))?;
            return Ok(self.finish_success(desired_enabled, effective).await);
        }

        if self.sleeping_was_running.lock().await.take() != Some(true) {
            let effective = core
                .tun_effective_enabled()
                .await
                .map_err(|error| TunCommandError::new("coreStateReadFailed", error))?;
            return Ok(self.finish_success(desired_enabled, effective).await);
        }

        let runtime_controlled = if desired_enabled && !authorized {
            controlled_with_tun_enabled(controlled.clone(), false)
                .map_err(|error| TunCommandError::new("invalidConfig", error))?
        } else {
            controlled.clone()
        };
        let mut runtime = profiles
            .selected_runtime_config_with_controlled(config, runtime_controlled)
            .map_err(|error| TunCommandError::new("runtimeGenerationFailed", error))?;
        if desired_enabled && !authorized {
            runtime = controlled_with_tun_enabled(runtime, false)
                .map_err(|error| TunCommandError::new("invalidConfig", error))?;
        }
        if let Err(message) = core.ensure_operation_with_runtime_config(runtime).await {
            let mut error = TunCommandError::new("reconcileFailed", message);
            error.core_snapshot = core.transaction_snapshot().await.ok().map(Box::new);
            return Err(self.finish_error_with_known_state(error).await);
        }

        if let Err(message) = core.active_controller().await {
            let mut error = TunCommandError::new(
                "controllerUnavailable",
                format!("Mihomo controller capability is unavailable after wake: {message}"),
            );
            error.uncertain = true;
            error.core_snapshot = core.transaction_snapshot().await.ok().map(Box::new);
            return Err(self.finish_error_with_known_state(error).await);
        }

        let effective = core
            .tun_effective_enabled()
            .await
            .map_err(|error| TunCommandError::new("coreStateReadFailed", error))?;
        if desired_enabled && !authorized {
            let error = TunCommandError::new(
                "authorizationLost",
                "TUN administrator authorization session is no longer available after wake",
            );
            let mut snapshot = self.snapshot.lock().await;
            snapshot.desired_enabled = true;
            snapshot.effective_enabled = false;
            snapshot.transition_phase = TunTransitionPhase::Idle;
            snapshot.last_error = Some(error.clone());
            return Err(error);
        }
        Ok(self.finish_success(desired_enabled, effective).await)
    }

    async fn set_enabled<F, H>(
        &self,
        config: &ConfigState,
        profiles: &ProfileState,
        core: &CoreState,
        requested_enabled: bool,
        mut publish: F,
        mut before_cas: H,
    ) -> Result<TunState, TunCommandError>
    where
        F: FnMut(Value) -> Result<(), String>,
        H: FnMut(&ConfigState, &CoreState, usize),
    {
        const MAX_CAS_ATTEMPTS: usize = 3;

        if self.is_closing() {
            return Err(TunCommandError::new(
                "shuttingDown",
                "application is shutting down",
            ));
        }
        let _transition = self.transition.lock().await;
        if self.is_closing() {
            return Err(TunCommandError::new(
                "shuttingDown",
                "application is shutting down",
            ));
        }
        let _profile_mutation = profiles.lock_mutations().await;
        let mut target_enabled = requested_enabled;
        let mut terminal_error: Option<TunCommandError> = None;

        for attempt in 0..MAX_CAS_ATTEMPTS {
            self.set_transition_phase(if target_enabled {
                TunTransitionPhase::Enabling
            } else {
                TunTransitionPhase::Disabling
            })
            .await;

            // The synchronous ConfigState lock is acquired and released entirely inside this
            // call; no config guard survives any authorization or core await below.
            let (previous_controlled, revision) =
                match config.controlled_mihomo_config_with_revision() {
                    Ok(snapshot) => snapshot,
                    Err(message) => {
                        return Err(self
                            .finish_error(
                                config,
                                core,
                                TunCommandError::new("configReadFailed", message),
                            )
                            .await)
                    }
                };
            let previous_enabled = controlled_tun_enabled(&previous_controlled);
            let effective_enabled = match core.tun_effective_enabled().await {
                Ok(effective) => effective,
                Err(message) => {
                    return Err(self
                        .finish_error(
                            config,
                            core,
                            TunCommandError::new("coreStateReadFailed", message),
                        )
                        .await)
                }
            };

            if terminal_error.is_some() && !previous_enabled && !effective_enabled {
                return Err(self
                    .finish_error(config, core, terminal_error.take().unwrap())
                    .await);
            }
            if terminal_error.is_none()
                && previous_enabled == target_enabled
                && effective_enabled == target_enabled
            {
                return Ok(self
                    .finish_success(previous_enabled, effective_enabled)
                    .await);
            }

            let candidate_controlled =
                match controlled_with_tun_enabled(previous_controlled.clone(), target_enabled) {
                    Ok(candidate) => candidate,
                    Err(message) => {
                        return Err(self
                            .finish_error(
                                config,
                                core,
                                TunCommandError::new("invalidConfig", message),
                            )
                            .await)
                    }
                };

            if target_enabled {
                {
                    let mut snapshot = self.snapshot.lock().await;
                    snapshot.authorization_state = TunAuthorizationState::Authorizing;
                    snapshot.transition_phase = TunTransitionPhase::Authorizing;
                    snapshot.last_error = None;
                }
                if let Err(error) = self.authorizer.authorize().await {
                    let command_error = authorization_command_error(error);
                    {
                        let mut snapshot = self.snapshot.lock().await;
                        snapshot.authorization_state =
                            if command_error.code == "authorizationCancelled" {
                                TunAuthorizationState::Cancelled
                            } else {
                                TunAuthorizationState::Failed
                            };
                    }
                    return Err(self.finish_error(config, core, command_error).await);
                }
                {
                    let mut snapshot = self.snapshot.lock().await;
                    snapshot.authorization_state = TunAuthorizationState::Authorized;
                    snapshot.transition_phase = TunTransitionPhase::Enabling;
                }
            }

            let previous_runtime = match profiles
                .selected_runtime_config_with_controlled(config, previous_controlled.clone())
            {
                Ok(runtime) => runtime,
                Err(message) => {
                    return Err(self
                        .finish_error(
                            config,
                            core,
                            TunCommandError::new("runtimeGenerationFailed", message),
                        )
                        .await)
                }
            };
            let candidate_runtime = match profiles
                .selected_runtime_config_with_controlled(config, candidate_controlled.clone())
            {
                Ok(runtime) => runtime,
                Err(message) => {
                    return Err(self
                        .finish_error(
                            config,
                            core,
                            TunCommandError::new("runtimeGenerationFailed", message),
                        )
                        .await)
                }
            };

            let transaction = match core
                .begin_delayed_restart_transaction(candidate_runtime, previous_runtime)
                .await
            {
                Ok(transaction) => transaction,
                Err(DelayedRestartBeginError::Restored {
                    message,
                    lease_failure,
                }) => {
                    if target_enabled
                        && lease_failure
                            == Some(crate::tun::lease::LeaseFailureKind::PermissionDenied)
                    {
                        let mut error = TunCommandError::new(
                            "permissionDenied",
                            "Mihomo could not create the TUN interface with administrator privileges",
                        );
                        error.rollback_status = TunRollbackStatus::Succeeded;
                        terminal_error = Some(error);
                        target_enabled = false;
                        continue;
                    }
                    let mut error = TunCommandError::new("transitionFailed", message);
                    error.rollback_status = TunRollbackStatus::Succeeded;
                    return Err(self.finish_error(config, core, error).await);
                }
                Err(DelayedRestartBeginError::Uncertain {
                    message,
                    lease_failure,
                }) => {
                    let code = if lease_failure
                        == Some(crate::tun::lease::LeaseFailureKind::PermissionDenied)
                    {
                        "permissionDenied"
                    } else {
                        "transitionFailed"
                    };
                    let mut error = TunCommandError::new(code, message);
                    error.rollback_status = TunRollbackStatus::Failed;
                    error.uncertain = true;
                    return Err(self.finish_error(config, core, error).await);
                }
            };

            before_cas(config, core, attempt);
            match config.set_controlled_mihomo_config_if_revision(candidate_controlled, revision) {
                Ok(Some((committed, _))) => {
                    core.commit_delayed_restart_transaction(transaction);
                    let desired_enabled = controlled_tun_enabled(&committed);
                    let publish_result = publish(public_mihomo_config(committed));
                    let effective_result = core.tun_effective_enabled().await;
                    if let Err(state_error) = effective_result.as_ref() {
                        let mut message = format!(
                            "TUN configuration was committed, but effective core state could not be read: {state_error}"
                        );
                        if let Err(publish_error) = publish_result {
                            message = format!(
                                "{message}; the committed configuration event also could not be published: {publish_error}"
                            );
                        }
                        let mut error = TunCommandError::new("committedStateReadFailed", message);
                        error.uncertain = true;
                        return Err(self
                            .finish_committed_error(desired_enabled, core, error)
                            .await);
                    }
                    let effective_enabled = effective_result.expect("checked above");
                    if let Some(mut error) = terminal_error.take() {
                        if let Err(publish_error) = publish_result {
                            error.message = format!(
                                "{}; the disabled state was committed but its configuration event could not be published: {publish_error}",
                                error.message
                            );
                        }
                        self.finish_success(desired_enabled, effective_enabled)
                            .await;
                        return Err(self.finish_error_with_known_state(error).await);
                    }
                    if let Err(message) = publish_result {
                        let error = TunCommandError::new(
                            "committedButNotPublished",
                            format!(
                                "TUN state was committed, but the configuration event could not be published: {message}"
                            ),
                        );
                        self.finish_success(desired_enabled, effective_enabled)
                            .await;
                        return Err(self.finish_error_with_known_state(error).await);
                    }
                    return Ok(self
                        .finish_success(desired_enabled, effective_enabled)
                        .await);
                }
                Ok(None) => {
                    self.set_transition_phase(TunTransitionPhase::RollingBack)
                        .await;
                    if let Err(rollback) =
                        core.rollback_delayed_restart_transaction(transaction).await
                    {
                        let mut error = TunCommandError::new(
                            "rollbackFailed",
                            format!(
                                "controlled Mihomo configuration changed concurrently and runtime rollback failed: {}",
                                rollback.message
                            ),
                        );
                        error.rollback_status = TunRollbackStatus::Failed;
                        error.uncertain = true;
                        error.core_snapshot = Some(Box::new(rollback.snapshot));
                        return Err(self.finish_error(config, core, error).await);
                    }
                    if attempt + 1 == MAX_CAS_ATTEMPTS {
                        let mut error = TunCommandError::new(
                            "configConflict",
                            "controlled Mihomo configuration kept changing during the TUN transition",
                        );
                        error.rollback_status = TunRollbackStatus::Succeeded;
                        return Err(self.finish_error(config, core, error).await);
                    }
                }
                Err(message) => {
                    self.set_transition_phase(TunTransitionPhase::RollingBack)
                        .await;
                    match core.rollback_delayed_restart_transaction(transaction).await {
                        Ok(_) => {
                            let mut error =
                                TunCommandError::new("configPersistenceFailed", message);
                            error.rollback_status = TunRollbackStatus::Succeeded;
                            return Err(self.finish_error(config, core, error).await);
                        }
                        Err(rollback) => {
                            let mut error = TunCommandError::new(
                                "rollbackFailed",
                                format!(
                                    "controlled Mihomo configuration could not be persisted: {message}; runtime rollback also failed: {}",
                                    rollback.message
                                ),
                            );
                            error.rollback_status = TunRollbackStatus::Failed;
                            error.uncertain = true;
                            error.core_snapshot = Some(Box::new(rollback.snapshot));
                            return Err(self.finish_error(config, core, error).await);
                        }
                    }
                }
            }
        }
        unreachable!("bounded TUN CAS loop returns from every terminal branch")
    }

    // Transaction callbacks stay separate from the borrowed state owners.
    #[allow(clippy::too_many_arguments)]
    async fn apply_settings<FM, FA, H>(
        &self,
        config: &ConfigState,
        profiles: &ProfileState,
        core: &CoreState,
        settings: &TunSettings,
        mut publish_mihomo: FM,
        mut publish_app: FA,
        mut before_cas: H,
    ) -> Result<TunState, TunCommandError>
    where
        FM: FnMut(Value) -> Result<(), String>,
        FA: FnMut(Value) -> Result<(), String>,
        H: FnMut(&ConfigState, &CoreState, usize),
    {
        const MAX_CAS_ATTEMPTS: usize = 3;

        if self.is_closing() {
            return Err(TunCommandError::new(
                "shuttingDown",
                "application is shutting down",
            ));
        }
        let _transition = self.transition.lock().await;
        if self.is_closing() {
            return Err(TunCommandError::new(
                "shuttingDown",
                "application is shutting down",
            ));
        }
        let _profile_mutation = profiles.lock_mutations().await;
        for attempt in 0..MAX_CAS_ATTEMPTS {
            self.set_transition_phase(TunTransitionPhase::ApplyingSettings)
                .await;
            let (previous_controlled, mihomo_revision) =
                match config.controlled_mihomo_config_with_revision() {
                    Ok(snapshot) => snapshot,
                    Err(message) => {
                        return Err(self
                            .finish_error(
                                config,
                                core,
                                TunCommandError::new("configReadFailed", message),
                            )
                            .await)
                    }
                };
            let (previous_app, app_revision) = match config.app_config_with_revision() {
                Ok(snapshot) => snapshot,
                Err(message) => {
                    return Err(self
                        .finish_error(
                            config,
                            core,
                            TunCommandError::new("appConfigReadFailed", message),
                        )
                        .await)
                }
            };
            let candidate_controlled =
                match controlled_with_tun_settings(previous_controlled.clone(), settings) {
                    Ok(candidate) => candidate,
                    Err(message) => {
                        return Err(self
                            .finish_error(
                                config,
                                core,
                                TunCommandError::new("invalidConfig", message),
                            )
                            .await)
                    }
                };
            let auto_set_dns = settings.auto_set_dns.filter(|requested| {
                previous_app.get("autoSetDNS").and_then(Value::as_bool) != Some(*requested)
            });
            let mihomo_changed = candidate_controlled != previous_controlled;

            if !mihomo_changed {
                if let Some(auto_set_dns) = auto_set_dns {
                    before_cas(config, core, attempt);
                    match config.patch_app_config_if_revision(
                        serde_json::json!({ "autoSetDNS": auto_set_dns }),
                        app_revision,
                    ) {
                        Ok(Some(committed_app)) => {
                            let event_error = publish_app(committed_app).err();
                            let desired_enabled = controlled_tun_enabled(&previous_controlled);
                            let effective_enabled = match core.tun_effective_enabled().await {
                                Ok(effective) => effective,
                                Err(message) => {
                                    let mut error = TunCommandError::new(
                                        "committedStateReadFailed",
                                        format!(
                                            "TUN app settings were committed, but effective core state could not be read: {message}"
                                        ),
                                    );
                                    if let Some(event_error) = event_error {
                                        error.message = format!(
                                            "{}; the committed app configuration event also failed: {event_error}",
                                            error.message
                                        );
                                    }
                                    error.uncertain = true;
                                    return Err(self
                                        .finish_committed_error(desired_enabled, core, error)
                                        .await);
                                }
                            };
                            self.finish_success(desired_enabled, effective_enabled).await;
                            if let Some(message) = event_error {
                                return Err(self
                                    .finish_error_with_known_state(TunCommandError::new(
                                        "committedButNotPublished",
                                        format!(
                                            "TUN app settings were committed, but the configuration event could not be published: {message}"
                                        ),
                                    ))
                                    .await);
                            }
                            return Ok(self.snapshot().await);
                        }
                        Ok(None) if attempt + 1 < MAX_CAS_ATTEMPTS => continue,
                        Ok(None) => {
                            return Err(self
                                .finish_error(
                                    config,
                                    core,
                                    TunCommandError::new(
                                        "configConflict",
                                        "app configuration kept changing while TUN settings were applied",
                                    ),
                                )
                                .await)
                        }
                        Err(message) => {
                            return Err(self
                                .finish_error(
                                    config,
                                    core,
                                    TunCommandError::new("configPersistenceFailed", message),
                                )
                                .await)
                        }
                    }
                }

                let desired_enabled = controlled_tun_enabled(&previous_controlled);
                let effective_enabled = match core.tun_effective_enabled().await {
                    Ok(effective) => effective,
                    Err(message) => {
                        return Err(self
                            .finish_error(
                                config,
                                core,
                                TunCommandError::new("coreStateReadFailed", message),
                            )
                            .await)
                    }
                };
                return Ok(self
                    .finish_success(desired_enabled, effective_enabled)
                    .await);
            }

            let previous_runtime = match profiles
                .selected_runtime_config_with_controlled(config, previous_controlled.clone())
            {
                Ok(runtime) => runtime,
                Err(message) => {
                    return Err(self
                        .finish_error(
                            config,
                            core,
                            TunCommandError::new("runtimeGenerationFailed", message),
                        )
                        .await)
                }
            };
            let candidate_runtime = match profiles
                .selected_runtime_config_with_controlled(config, candidate_controlled.clone())
            {
                Ok(runtime) => runtime,
                Err(message) => {
                    return Err(self
                        .finish_error(
                            config,
                            core,
                            TunCommandError::new("runtimeGenerationFailed", message),
                        )
                        .await)
                }
            };
            let transaction = match core
                .begin_apply_runtime_transaction(candidate_runtime, previous_runtime)
                .await
            {
                Ok(transaction) => transaction,
                Err(ApplyRuntimeBeginError::Restored {
                    message,
                    lease_failure,
                }) => {
                    let code = if lease_failure
                        == Some(crate::tun::lease::LeaseFailureKind::PermissionDenied)
                    {
                        "permissionDenied"
                    } else {
                        "settingsTransitionFailed"
                    };
                    let mut error = TunCommandError::new(code, message);
                    error.rollback_status = TunRollbackStatus::Succeeded;
                    return Err(self.finish_error(config, core, error).await);
                }
                Err(ApplyRuntimeBeginError::Uncertain {
                    message,
                    lease_failure,
                }) => {
                    let code = if lease_failure
                        == Some(crate::tun::lease::LeaseFailureKind::PermissionDenied)
                    {
                        "permissionDenied"
                    } else {
                        "settingsTransitionFailed"
                    };
                    let mut error = TunCommandError::new(code, message);
                    error.rollback_status = TunRollbackStatus::Failed;
                    error.uncertain = true;
                    return Err(self.finish_error(config, core, error).await);
                }
            };

            before_cas(config, core, attempt);
            match config.set_controlled_mihomo_and_auto_dns_if_revisions(
                candidate_controlled,
                auto_set_dns,
                mihomo_revision,
                app_revision,
            ) {
                Ok(Some(committed)) => {
                    core.commit_apply_runtime_transaction(transaction).await;
                    let desired_enabled = controlled_tun_enabled(&committed.mihomo_config);
                    let mut event_errors = Vec::new();
                    if let Err(error) =
                        publish_mihomo(public_mihomo_config(committed.mihomo_config))
                    {
                        event_errors.push(error);
                    }
                    if let Some(app_config) = committed.app_config {
                        if let Err(error) = publish_app(app_config) {
                            event_errors.push(error);
                        }
                    }
                    let effective_enabled = match core.tun_effective_enabled().await {
                        Ok(effective) => effective,
                        Err(message) => {
                            let mut error = TunCommandError::new(
                                "committedStateReadFailed",
                                format!(
                                    "TUN settings were committed, but effective core state could not be read: {message}"
                                ),
                            );
                            if !event_errors.is_empty() {
                                error.message = format!(
                                    "{}; committed configuration events also failed: {}",
                                    error.message,
                                    event_errors.join("; ")
                                );
                            }
                            error.uncertain = true;
                            return Err(self
                                .finish_committed_error(desired_enabled, core, error)
                                .await);
                        }
                    };
                    self.finish_success(desired_enabled, effective_enabled)
                        .await;
                    if !event_errors.is_empty() {
                        return Err(self
                            .finish_error_with_known_state(TunCommandError::new(
                                "committedButNotPublished",
                                format!(
                                    "TUN settings were committed, but configuration events could not be published: {}",
                                    event_errors.join("; ")
                                ),
                            ))
                            .await);
                    }
                    return Ok(self.snapshot().await);
                }
                Ok(None) => {
                    self.set_transition_phase(TunTransitionPhase::RollingBack)
                        .await;
                    if let Err(rollback) =
                        core.rollback_apply_runtime_transaction(transaction).await
                    {
                        let mut error = TunCommandError::new(
                            "rollbackFailed",
                            format!(
                                "configuration changed concurrently and TUN settings rollback failed: {}",
                                rollback.message
                            ),
                        );
                        error.rollback_status = TunRollbackStatus::Failed;
                        error.uncertain = true;
                        error.core_snapshot = Some(Box::new(rollback.snapshot));
                        return Err(self.finish_error(config, core, error).await);
                    }
                    if attempt + 1 == MAX_CAS_ATTEMPTS {
                        let mut error = TunCommandError::new(
                            "configConflict",
                            "configuration kept changing while TUN settings were applied",
                        );
                        error.rollback_status = TunRollbackStatus::Succeeded;
                        return Err(self.finish_error(config, core, error).await);
                    }
                }
                Err(persistence) => {
                    self.set_transition_phase(TunTransitionPhase::RollingBack)
                        .await;
                    match core.rollback_apply_runtime_transaction(transaction).await {
                        Ok(_) => {
                            let code = if persistence.uncertain {
                                "rollbackFailed"
                            } else {
                                "configPersistenceFailed"
                            };
                            let mut error = TunCommandError::new(code, persistence.message);
                            error.rollback_status = if persistence.uncertain {
                                TunRollbackStatus::Failed
                            } else {
                                TunRollbackStatus::Succeeded
                            };
                            error.uncertain = persistence.uncertain;
                            return Err(self.finish_error(config, core, error).await);
                        }
                        Err(rollback) => {
                            let mut error = TunCommandError::new(
                                "rollbackFailed",
                                format!(
                                    "TUN settings could not be persisted: {}; runtime rollback also failed: {}",
                                    persistence.message, rollback.message
                                ),
                            );
                            error.rollback_status = TunRollbackStatus::Failed;
                            error.uncertain = true;
                            error.core_snapshot = Some(Box::new(rollback.snapshot));
                            return Err(self.finish_error(config, core, error).await);
                        }
                    }
                }
            }
        }
        unreachable!("bounded TUN settings CAS loop returns from every terminal branch")
    }

    async fn set_transition_phase(&self, phase: TunTransitionPhase) {
        let mut snapshot = self.snapshot.lock().await;
        snapshot.transition_phase = phase;
        snapshot.last_error = None;
    }

    async fn finish_success(&self, desired_enabled: bool, effective_enabled: bool) -> TunState {
        {
            let mut snapshot = self.snapshot.lock().await;
            snapshot.desired_enabled = desired_enabled;
            snapshot.effective_enabled = effective_enabled;
            snapshot.transition_phase = TunTransitionPhase::Idle;
            snapshot.last_error = None;
        }
        self.snapshot().await
    }

    async fn finish_committed_error(
        &self,
        desired_enabled: bool,
        core: &CoreState,
        mut error: TunCommandError,
    ) -> TunCommandError {
        if error.core_snapshot.is_none() {
            error.core_snapshot = core.transaction_snapshot().await.ok().map(Box::new);
        }
        let mut snapshot = self.snapshot.lock().await;
        snapshot.desired_enabled = desired_enabled;
        snapshot.transition_phase = TunTransitionPhase::Idle;
        snapshot.last_error = Some(error.clone());
        error
    }

    async fn finish_error_with_known_state(&self, error: TunCommandError) -> TunCommandError {
        let mut snapshot = self.snapshot.lock().await;
        snapshot.transition_phase = TunTransitionPhase::Idle;
        snapshot.last_error = Some(error.clone());
        error
    }

    async fn finish_error(
        &self,
        config: &ConfigState,
        core: &CoreState,
        mut error: TunCommandError,
    ) -> TunCommandError {
        let desired = match config.controlled_mihomo_config_if_present() {
            Ok(config) => Some(config.as_ref().is_some_and(controlled_tun_enabled)),
            Err(state_error) => {
                error.uncertain = true;
                error.message = format!(
                    "{}; desired TUN state could not be read and the last known value was retained: {state_error}",
                    error.message
                );
                None
            }
        };
        let effective = match core.tun_effective_enabled().await {
            Ok(effective) => Some(effective),
            Err(state_error) => {
                error.uncertain = true;
                error.message = format!(
                    "{}; effective TUN state could not be read and the last known value was retained: {state_error}",
                    error.message
                );
                None
            }
        };
        if error.core_snapshot.is_none() {
            match core.transaction_snapshot().await {
                Ok(snapshot) => error.core_snapshot = Some(Box::new(snapshot)),
                Err(snapshot_error) => {
                    error.uncertain = true;
                    error.message = format!(
                        "{}; core state snapshot could not be read: {snapshot_error}",
                        error.message
                    );
                }
            }
        }
        let mut snapshot = self.snapshot.lock().await;
        if let Some(desired) = desired {
            snapshot.desired_enabled = desired;
        }
        if let Some(effective) = effective {
            snapshot.effective_enabled = effective;
        }
        snapshot.transition_phase = TunTransitionPhase::Idle;
        snapshot.last_error = Some(error.clone());
        error
    }
}

fn controlled_tun_enabled(config: &Value) -> bool {
    config
        .get("tun")
        .and_then(|tun| tun.get("enable"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn commit_startup_tun_disabled<F, H>(
    config: &ConfigState,
    mut controlled: Value,
    mut revision: u64,
    publish: &mut F,
    before_cas: &mut H,
) -> Result<(Value, Option<String>), TunCommandError>
where
    F: FnMut(Value) -> Result<(), String>,
    H: FnMut(&ConfigState, usize),
{
    const MAX_CAS_ATTEMPTS: usize = 3;

    for attempt in 0..MAX_CAS_ATTEMPTS {
        let candidate = controlled_with_tun_enabled(controlled, false)
            .map_err(|message| TunCommandError::new("invalidConfig", message))?;
        before_cas(config, attempt);
        match config.set_controlled_mihomo_config_if_revision(candidate, revision) {
            Ok(Some((committed, _))) => {
                let event_error = publish(public_mihomo_config(committed.clone())).err();
                return Ok((committed, event_error));
            }
            Ok(None) if attempt + 1 < MAX_CAS_ATTEMPTS => {
                (controlled, revision) = config
                    .controlled_mihomo_config_with_revision()
                    .map_err(|message| TunCommandError::new("configReadFailed", message))?;
            }
            Ok(None) => {
                return Err(TunCommandError::new(
                    "configConflict",
                    "controlled Mihomo configuration kept changing while disabling TUN during startup recovery",
                ));
            }
            Err(message) => {
                return Err(TunCommandError::new("configPersistenceFailed", message));
            }
        }
    }
    unreachable!("bounded startup TUN CAS loop returns from every terminal branch")
}

fn controlled_with_tun_enabled(mut config: Value, enabled: bool) -> Result<Value, String> {
    let root = config
        .as_object_mut()
        .ok_or_else(|| "controlled Mihomo configuration must be an object".to_string())?;
    set_nested_bool(root, "tun", "enable", enabled)?;
    if enabled {
        set_nested_bool(root, "dns", "enable", true)?;
    }
    Ok(config)
}

fn controlled_with_tun_settings(
    mut config: Value,
    settings: &TunSettings,
) -> Result<Value, String> {
    let root = config
        .as_object_mut()
        .ok_or_else(|| "controlled Mihomo configuration must be an object".to_string())?;
    let tun = root
        .entry("tun".to_string())
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or_else(|| "controlled Mihomo tun setting must be an object".to_string())?;

    macro_rules! insert_setting {
        ($field:expr, $value:expr) => {
            if let Some(value) = $value.as_ref() {
                tun.insert(
                    $field.to_string(),
                    serde_json::to_value(value).map_err(|error| {
                        format!("failed to encode TUN setting {}: {error}", $field)
                    })?,
                );
            }
        };
    }

    insert_setting!("stack", settings.stack);
    insert_setting!("auto-route", settings.auto_route);
    insert_setting!("auto-redirect", settings.auto_redirect);
    insert_setting!("auto-detect-interface", settings.auto_detect_interface);
    insert_setting!("dns-hijack", settings.dns_hijack);
    insert_setting!("device", settings.device);
    insert_setting!("mtu", settings.mtu);
    insert_setting!("strict-route", settings.strict_route);
    insert_setting!("gso", settings.gso);
    insert_setting!("gso-max-size", settings.gso_max_size);
    insert_setting!("udp-timeout", settings.udp_timeout);
    insert_setting!(
        "endpoint-independent-nat",
        settings.endpoint_independent_nat
    );
    insert_setting!("route-address-set", settings.route_address_set);
    insert_setting!(
        "route-exclude-address-set",
        settings.route_exclude_address_set
    );
    insert_setting!("route-address", settings.route_address);
    insert_setting!("route-exclude-address", settings.route_exclude_address);
    insert_setting!("include-interface", settings.include_interface);
    insert_setting!("exclude-interface", settings.exclude_interface);
    Ok(config)
}

fn set_nested_bool(
    root: &mut Map<String, Value>,
    section: &str,
    field: &str,
    value: bool,
) -> Result<(), String> {
    let section_value = root
        .entry(section.to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    let section_value = section_value
        .as_object_mut()
        .ok_or_else(|| format!("controlled Mihomo {section} setting must be an object"))?;
    section_value.insert(field.to_string(), Value::Bool(value));
    Ok(())
}

fn authorization_command_error(error: AuthorizationError) -> TunCommandError {
    match error {
        AuthorizationError::Cancelled => TunCommandError::new(
            "authorizationCancelled",
            "TUN administrator authorization was cancelled",
        ),
        AuthorizationError::TimedOut => TunCommandError::new(
            "authorizationTimedOut",
            "TUN administrator authorization timed out",
        ),
        AuthorizationError::PathPolicy(message) => TunCommandError::new(
            "pathPolicyRejected",
            format!("TUN path policy rejected the session: {message}"),
        ),
        AuthorizationError::Handshake(message) => TunCommandError::new(
            "authorizationHandshakeFailed",
            format!("TUN supervisor handshake failed: {message}"),
        ),
        AuthorizationError::Launch(message) => TunCommandError::new(
            "authorizationFailed",
            format!("TUN authorization failed: {message}"),
        ),
    }
}

#[tauri::command]
pub async fn get_tun_state(
    state: State<'_, TunCommandState>,
    config: State<'_, ConfigState>,
    core: State<'_, CoreState>,
) -> Result<TunState, TunCommandError> {
    read_tun_state_snapshot(&state, &config, &core).await
}

pub async fn read_tun_state_snapshot(
    state: &TunCommandState,
    config: &ConfigState,
    core: &CoreState,
) -> Result<TunState, TunCommandError> {
    let desired_enabled = config
        .controlled_mihomo_config_if_present()
        .map_err(|error| TunCommandError::new("configReadFailed", error))?
        .as_ref()
        .and_then(|config| config.get("tun"))
        .and_then(|tun| tun.get("enable"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let effective_enabled = core
        .tun_effective_enabled()
        .await
        .map_err(|error| TunCommandError::new("coreStateReadFailed", error))?;
    Ok(state
        .authoritative_snapshot(desired_enabled, effective_enabled)
        .await)
}

#[tauri::command]
pub async fn authorize_tun_session(
    app: AppHandle,
    state: State<'_, TunCommandState>,
) -> Result<TunState, TunCommandError> {
    let result = state.authorize_session().await;
    emit_tun_result(&app, &result);
    result
}

#[tauri::command]
pub async fn set_tun_enabled(
    app: AppHandle,
    state: State<'_, TunCommandState>,
    dns: State<'_, DnsOwnershipState>,
    config: State<'_, ConfigState>,
    profiles: State<'_, ProfileState>,
    core: State<'_, CoreState>,
    enable: bool,
) -> Result<TunState, TunCommandError> {
    set_tun_enabled_transaction(&app, &state, &dns, &config, &profiles, &core, enable).await
}

/// Runs the same transactional TUN transition used by the frontend command.
///
/// Native integrations such as the macOS tray must use this path rather than
/// mutating the persisted config directly so DNS, Core and rollback semantics
/// remain identical across entry points.
pub async fn set_tun_enabled_transaction(
    app: &AppHandle,
    state: &TunCommandState,
    dns: &DnsOwnershipState,
    config: &ConfigState,
    profiles: &ProfileState,
    core: &CoreState,
    enable: bool,
) -> Result<TunState, TunCommandError> {
    let result = state
        .set_enabled(
            config,
            profiles,
            core,
            enable,
            |controlled| {
                app.emit("config://mihomo-changed", controlled)
                    .map_err(|error| format!("failed to emit Mihomo configuration change: {error}"))
            },
            |_, _, _| {},
        )
        .await;
    let result = settle_dns_reconcile(state, config, core, dns, result).await;
    emit_tun_result(app, &result);
    result
}

#[tauri::command]
pub async fn apply_tun_settings(
    app: AppHandle,
    state: State<'_, TunCommandState>,
    dns: State<'_, DnsOwnershipState>,
    config: State<'_, ConfigState>,
    profiles: State<'_, ProfileState>,
    core: State<'_, CoreState>,
    settings: TunSettings,
) -> Result<TunState, TunCommandError> {
    let result = state
        .apply_settings(
            &config,
            &profiles,
            &core,
            &settings,
            |controlled| {
                app.emit("config://mihomo-changed", controlled)
                    .map_err(|error| format!("failed to emit Mihomo configuration change: {error}"))
            },
            |app_config| {
                app.emit("config://app-changed", app_config)
                    .map_err(|error| format!("failed to emit app configuration change: {error}"))
            },
            |_, _, _| {},
        )
        .await;
    let result = settle_dns_reconcile(&state, &config, &core, &dns, result).await;
    emit_tun_result(&app, &result);
    result
}

fn emit_tun_result(app: &AppHandle, result: &Result<TunState, TunCommandError>) {
    match result {
        Ok(snapshot) => {
            let _ = app.emit("tun://state-changed", snapshot.clone());
        }
        Err(error) => {
            let _ = app.emit("tun://state-error", error.clone());
        }
    }
}

#[tauri::command]
pub async fn recover_tun_on_webview_ready(
    app: AppHandle,
    window: tauri::WebviewWindow,
) -> Result<TunState, TunCommandError> {
    validate_recovery_window_label(window.label())?;

    let worker_app = app.clone();
    let result = await_detached_startup_recovery(async move {
        let state = worker_app.state::<TunCommandState>();
        let migration = worker_app.state::<LegacyMigrationState>();
        let config = worker_app.state::<ConfigState>();
        let profiles = worker_app.state::<ProfileState>();
        let core = worker_app.state::<CoreState>();
        let dns = worker_app.state::<DnsOwnershipState>();
        let result = state
            .recover_on_webview_ready(
                &migration,
                &config,
                &profiles,
                &core,
                |controlled| {
                    worker_app
                        .emit("config://mihomo-changed", controlled)
                        .map_err(|error| {
                            format!("failed to emit Mihomo configuration change: {error}")
                        })
                },
                |_, _| {},
            )
            .await;
        settle_dns_reconcile(&state, &config, &core, &dns, result).await
    })
    .await;
    emit_tun_result(&app, &result);
    result
}

pub(crate) async fn reconcile_owned_dns(
    dns: &DnsOwnershipState,
    config: &ConfigState,
    core: &CoreState,
) -> Result<(), String> {
    let auto_set_dns = config.app_config()?;
    dns.import_legacy_origin(auto_set_dns.get("originDNS").and_then(Value::as_str))
        .await?;
    let auto_set_dns = auto_set_dns
        .get("autoSetDNS")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let effective_tun = core.tun_effective_enabled().await?;
    dns.reconcile(auto_set_dns && effective_tun).await
}

pub(crate) async fn settle_dns_reconcile(
    state: &TunCommandState,
    config: &ConfigState,
    core: &CoreState,
    dns: &DnsOwnershipState,
    result: Result<TunState, TunCommandError>,
) -> Result<TunState, TunCommandError> {
    let dns_result = reconcile_owned_dns_stable(dns, config, core).await;
    match (result, dns_result) {
        (Ok(snapshot), Ok(())) => Ok(snapshot),
        (Err(error), Ok(())) => Err(error),
        (Ok(_), Err(message)) => {
            let mut error = TunCommandError::new(
                "dnsReconcileFailed",
                format!("TUN state was committed, but owned DNS reconciliation failed: {message}"),
            );
            error.uncertain = message.contains("rollback also failed");
            error.core_snapshot = core.transaction_snapshot().await.ok().map(Box::new);
            Err(state.finish_error_with_known_state(error).await)
        }
        (Err(mut error), Err(message)) => {
            error.message = format!(
                "{}; owned DNS reconciliation also failed: {message}",
                error.message
            );
            error.uncertain |= message.contains("rollback also failed");
            Err(state.finish_error_with_known_state(error).await)
        }
    }
}

pub(crate) async fn reconcile_owned_dns_stable(
    dns: &DnsOwnershipState,
    config: &ConfigState,
    core: &CoreState,
) -> Result<(), String> {
    for _ in 0..3 {
        let before = dns_reconcile_signature(config, core).await?;
        reconcile_owned_dns(dns, config, core).await?;
        let after = dns_reconcile_signature(config, core).await?;
        if before == after {
            return Ok(());
        }
    }
    Err("TUN and DNS state kept changing during ownership reconciliation".into())
}

async fn dns_reconcile_signature(
    config: &ConfigState,
    core: &CoreState,
) -> Result<(u64, u64, bool), String> {
    let (_, mihomo_revision) = config.controlled_mihomo_config_with_revision()?;
    let (_, app_revision) = config.app_config_with_revision()?;
    let effective = core.tun_effective_enabled().await?;
    Ok((mihomo_revision, app_revision, effective))
}

fn validate_recovery_window_label(label: &str) -> Result<(), TunCommandError> {
    if label == "main" {
        return Ok(());
    }
    Err(TunCommandError::new(
        "invalidRecoveryWindow",
        "TUN startup recovery can only be initiated by the main window",
    ))
}

async fn await_detached_startup_recovery<F>(future: F) -> Result<TunState, TunCommandError>
where
    F: Future<Output = Result<TunState, TunCommandError>> + Send + 'static,
{
    let (sender, receiver) = tokio::sync::oneshot::channel();
    tauri::async_runtime::spawn(async move {
        let _ = sender.send(future.await);
    });
    receiver.await.map_err(|error| {
        let mut command_error = TunCommandError::new(
            "startupRecoveryWorkerFailed",
            format!("TUN startup recovery worker did not complete: {error}"),
        );
        command_error.uncertain = true;
        command_error
    })?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        core::{
            CoreStatus, PrivilegedCoreLauncher, PrivilegedLaunchError, PrivilegedLaunchFuture,
            PrivilegedReloadFuture,
        },
        tun::lease::LeaseFailureKind,
    };
    use serde_json::json;
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        path::{Path, PathBuf},
        process::Stdio,
        sync::{
            atomic::{AtomicBool, AtomicUsize, Ordering},
            Mutex as StdMutex,
        },
    };
    use tokio::{
        sync::Notify,
        time::{sleep, timeout, Duration},
    };

    struct FakeAuthorizer {
        result: Mutex<Option<Result<(), AuthorizationError>>>,
        authorized: std::sync::atomic::AtomicBool,
        calls: AtomicUsize,
        active: AtomicUsize,
        max_active: AtomicUsize,
    }

    impl FakeAuthorizer {
        fn new(result: Result<(), AuthorizationError>) -> Self {
            Self {
                result: Mutex::new(Some(result)),
                authorized: std::sync::atomic::AtomicBool::new(false),
                calls: AtomicUsize::new(0),
                active: AtomicUsize::new(0),
                max_active: AtomicUsize::new(0),
            }
        }

        fn authorized() -> Self {
            let authorizer = Self::new(Ok(()));
            authorizer.authorized.store(true, Ordering::SeqCst);
            authorizer
        }
    }

    impl TunSessionAuthorizer for FakeAuthorizer {
        fn authorize<'a>(&'a self) -> TunAuthorizationFuture<'a> {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::SeqCst);
                let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
                self.max_active.fetch_max(active, Ordering::SeqCst);
                sleep(Duration::from_millis(10)).await;
                self.active.fetch_sub(1, Ordering::SeqCst);
                let result = self.result.lock().await.take().unwrap_or(Ok(()));
                if result.is_ok() {
                    self.authorized.store(true, Ordering::SeqCst);
                }
                result
            })
        }

        fn is_authorized<'a>(&'a self) -> TunAuthorizationStatusFuture<'a> {
            Box::pin(async move { self.authorized.load(Ordering::SeqCst) })
        }
    }

    struct BlockingAuthorizer {
        started: Notify,
        resume: Notify,
        authorized: AtomicBool,
    }

    impl BlockingAuthorizer {
        fn new() -> Self {
            Self {
                started: Notify::new(),
                resume: Notify::new(),
                authorized: AtomicBool::new(false),
            }
        }
    }

    impl TunSessionAuthorizer for BlockingAuthorizer {
        fn authorize<'a>(&'a self) -> TunAuthorizationFuture<'a> {
            Box::pin(async move {
                self.started.notify_one();
                self.resume.notified().await;
                self.authorized.store(true, Ordering::SeqCst);
                Ok(())
            })
        }

        fn is_authorized<'a>(&'a self) -> TunAuthorizationStatusFuture<'a> {
            Box::pin(async move { self.authorized.load(Ordering::SeqCst) })
        }
    }

    struct FakePrivilegedLauncher {
        root: PathBuf,
        script: PathBuf,
        sequence: AtomicUsize,
        payloads: StdMutex<Vec<String>>,
        reload_payloads: StdMutex<Vec<String>>,
        permission_denied: AtomicBool,
    }

    impl FakePrivilegedLauncher {
        fn new(root: &Path) -> Arc<Self> {
            let script = root.join("fake-privileged-lease");
            fs::write(
                &script,
                "#!/bin/sh\nmarker=\"$1\"\ntrap 'exit 0' TERM INT\ntouch \"$marker\"\nwhile :; do sleep 0.05; done\n",
            )
            .unwrap();
            fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
            Arc::new(Self {
                root: root.to_path_buf(),
                script,
                sequence: AtomicUsize::new(0),
                payloads: StdMutex::new(Vec::new()),
                reload_payloads: StdMutex::new(Vec::new()),
                permission_denied: AtomicBool::new(false),
            })
        }

        fn denying(root: &Path) -> Arc<Self> {
            let launcher = Self::new(root);
            launcher.permission_denied.store(true, Ordering::SeqCst);
            launcher
        }
    }

    impl PrivilegedCoreLauncher for FakePrivilegedLauncher {
        fn spawn<'a>(&'a self, config: String) -> PrivilegedLaunchFuture<'a> {
            Box::pin(async move {
                self.payloads.lock().unwrap().push(config);
                if self.permission_denied.load(Ordering::SeqCst) {
                    return Err(PrivilegedLaunchError::from_lease_failure(
                        LeaseFailureKind::PermissionDenied,
                        "fake administrator denial",
                    ));
                }

                let sequence = self.sequence.fetch_add(1, Ordering::SeqCst);
                let marker = self.root.join(format!("lease-ready-{sequence}"));
                let mut command = tokio::process::Command::new(&self.script);
                command
                    .arg(&marker)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .kill_on_drop(true);
                unsafe {
                    command.pre_exec(|| {
                        if libc::setpgid(0, 0) == -1 {
                            return Err(std::io::Error::last_os_error());
                        }
                        Ok(())
                    });
                }
                let mut child = command
                    .spawn()
                    .map_err(|error| PrivilegedLaunchError::from(error.to_string()))?;
                for _ in 0..100 {
                    if marker.is_file() {
                        return Ok(child);
                    }
                    if let Some(status) = child
                        .try_wait()
                        .map_err(|error| PrivilegedLaunchError::from(error.to_string()))?
                    {
                        return Err(format!("fake privileged lease exited early: {status}").into());
                    }
                    sleep(Duration::from_millis(5)).await;
                }
                Err("fake privileged lease did not become ready".into())
            })
        }

        fn reload<'a>(&'a self, config: String) -> PrivilegedReloadFuture<'a> {
            Box::pin(async move {
                let mut payloads = self.reload_payloads.lock().unwrap();
                payloads.push(config);
                Ok(payloads.len() as u64 + 1)
            })
        }
    }

    struct TransactionFixture {
        _directory: tempfile::TempDir,
        sidecar: PathBuf,
        config_root: PathBuf,
        migration: Arc<LegacyMigrationState>,
        config: Arc<ConfigState>,
        profiles: Arc<ProfileState>,
        core: Arc<CoreState>,
    }

    impl TransactionFixture {
        async fn new(
            initially_enabled: bool,
            initially_running: bool,
            dns_enabled: bool,
            launcher: Arc<dyn PrivilegedCoreLauncher>,
        ) -> Self {
            let directory = tempfile::tempdir().unwrap();
            let sidecar = directory.path().join("fake-mihomo");
            fs::write(
                &sidecar,
                "#!/bin/sh\nif [ \"$1\" = \"-t\" ]; then exit 0; fi\ntrap 'exit 0' TERM INT\nwhile :; do sleep 0.05; done\n",
            )
            .unwrap();
            fs::set_permissions(&sidecar, fs::Permissions::from_mode(0o755)).unwrap();

            let config_root = directory.path().join("config-root");
            let migration = Arc::new(
                LegacyMigrationState::new(config_root.clone(), directory.path().join("empty-home"))
                    .unwrap(),
            );
            let config = Arc::new(ConfigState::new(config_root.clone()));
            config
                .patch_controlled_mihomo_config(json!({
                    "tun": { "enable": initially_enabled },
                    "dns": { "enable": dns_enabled }
                }))
                .unwrap();
            let profiles = Arc::new(ProfileState::new(directory.path().join("profiles-root")));
            let core = Arc::new(CoreState::for_test_with_privileged_launcher(
                directory.path().join("core-root"),
                sidecar.clone(),
                launcher,
            ));
            core.skip_health_check_for_test();
            if initially_running {
                let runtime = profiles.selected_runtime_config(&config).unwrap();
                core.start_operation_with_runtime_config(runtime)
                    .await
                    .unwrap();
            }
            Self {
                _directory: directory,
                sidecar,
                config_root,
                migration,
                config,
                profiles,
                core,
            }
        }

        async fn stop(&self) {
            let _ = self.core.stop_for_test().await;
        }
    }

    #[test]
    fn state_snapshot_has_the_exact_typed_envelope() {
        let state = TunState::initial(true);
        assert_eq!(
            serde_json::to_value(state).unwrap(),
            serde_json::json!({
                "desiredEnabled": true,
                "effectiveEnabled": false,
                "authorizationState": "notAuthorized",
                "transitionPhase": "idle",
                "lastError": null
            })
        );
    }

    #[tokio::test]
    async fn wake_restarts_privileged_core_when_desired_and_authorized() {
        let root = tempfile::tempdir().unwrap();
        let launcher = FakePrivilegedLauncher::new(root.path());
        let fixture = TransactionFixture::new(true, false, false, launcher).await;
        let authorizer = Arc::new(FakeAuthorizer::authorized());
        let state = TunCommandState::new(true, authorizer);
        fixture
            .core
            .start_operation_with_runtime_config(
                fixture
                    .profiles
                    .selected_runtime_config(&fixture.config)
                    .unwrap(),
            )
            .await
            .unwrap();
        state
            .reconcile_after_power_event(
                SystemPowerEvent::WillSleep,
                &fixture.config,
                &fixture.profiles,
                &fixture.core,
            )
            .await
            .unwrap();

        let snapshot = state
            .reconcile_after_power_event(
                SystemPowerEvent::DidWake,
                &fixture.config,
                &fixture.profiles,
                &fixture.core,
            )
            .await
            .unwrap();

        assert!(snapshot.desired_enabled);
        assert!(snapshot.effective_enabled);
        assert_eq!(
            snapshot.authorization_state,
            TunAuthorizationState::Authorized
        );
        assert!(fixture.core.is_running().await.unwrap());
        assert!(fixture.core.tun_effective_enabled().await.unwrap());
        fixture.stop().await;
    }

    #[tokio::test]
    async fn wake_with_lost_authorization_keeps_desired_true_and_runs_direct_core() {
        let root = tempfile::tempdir().unwrap();
        let launcher = FakePrivilegedLauncher::new(root.path());
        let fixture = TransactionFixture::new(true, false, false, launcher).await;
        let state = TunCommandState::new(true, Arc::new(FakeAuthorizer::new(Ok(()))));
        fixture
            .core
            .start_operation_with_runtime_config(
                fixture
                    .profiles
                    .selected_runtime_config(&fixture.config)
                    .unwrap(),
            )
            .await
            .unwrap();
        state
            .reconcile_after_power_event(
                SystemPowerEvent::WillSleep,
                &fixture.config,
                &fixture.profiles,
                &fixture.core,
            )
            .await
            .unwrap();

        let error = state
            .reconcile_after_power_event(
                SystemPowerEvent::DidWake,
                &fixture.config,
                &fixture.profiles,
                &fixture.core,
            )
            .await
            .unwrap_err();

        assert_eq!(error.code, "authorizationLost");
        let snapshot = state.snapshot().await;
        assert!(snapshot.desired_enabled);
        assert!(!snapshot.effective_enabled);
        assert_eq!(
            snapshot.authorization_state,
            TunAuthorizationState::AuthorizationLost
        );
        assert!(fixture.core.is_running().await.unwrap());
        assert!(!fixture.core.tun_effective_enabled().await.unwrap());
        fixture.stop().await;
    }

    #[tokio::test]
    async fn wake_with_stored_disabled_state_uses_direct_core_without_authorization() {
        let root = tempfile::tempdir().unwrap();
        let launcher = FakePrivilegedLauncher::new(root.path());
        let fixture = TransactionFixture::new(false, false, false, launcher).await;
        let state = TunCommandState::new(false, Arc::new(FakeAuthorizer::new(Ok(()))));
        fixture
            .core
            .start_operation_with_runtime_config(
                fixture
                    .profiles
                    .selected_runtime_config(&fixture.config)
                    .unwrap(),
            )
            .await
            .unwrap();
        state
            .reconcile_after_power_event(
                SystemPowerEvent::WillSleep,
                &fixture.config,
                &fixture.profiles,
                &fixture.core,
            )
            .await
            .unwrap();

        let snapshot = state
            .reconcile_after_power_event(
                SystemPowerEvent::DidWake,
                &fixture.config,
                &fixture.profiles,
                &fixture.core,
            )
            .await
            .unwrap();

        assert!(!snapshot.desired_enabled);
        assert!(!snapshot.effective_enabled);
        assert_eq!(
            snapshot.authorization_state,
            TunAuthorizationState::NotAuthorized
        );
        assert!(fixture.core.is_running().await.unwrap());
        fixture.stop().await;
    }

    #[tokio::test]
    async fn wake_does_not_resurrect_a_core_that_was_stopped_before_sleep() {
        let root = tempfile::tempdir().unwrap();
        let launcher = FakePrivilegedLauncher::new(root.path());
        let fixture = TransactionFixture::new(true, false, false, launcher).await;
        let state = TunCommandState::new(true, Arc::new(FakeAuthorizer::authorized()));

        let snapshot = state
            .reconcile_after_power_event(
                SystemPowerEvent::DidWake,
                &fixture.config,
                &fixture.profiles,
                &fixture.core,
            )
            .await
            .unwrap();

        assert!(snapshot.desired_enabled);
        assert!(!snapshot.effective_enabled);
        assert!(!fixture.core.is_running().await.unwrap());
    }

    #[test]
    fn settings_accept_only_existing_typed_fields() {
        let settings: TunSettings = serde_json::from_value(serde_json::json!({
            "stack": "mixed",
            "autoRoute": true,
            "autoRedirect": false,
            "autoDetectInterface": true,
            "dnsHijack": ["any:53"],
            "device": "utun1500",
            "mtu": 1500,
            "strictRoute": false,
            "routeExcludeAddress": ["192.168.0.0/16"],
            "autoSetDNS": true
        }))
        .unwrap();
        assert_eq!(settings.stack, Some(TunStack::Mixed));
        assert_eq!(settings.auto_redirect, Some(false));
        assert_eq!(settings.auto_set_dns, Some(true));
        for forbidden in ["config", "path", "executable", "pid", "socket", "rawConfig"] {
            assert!(serde_json::from_value::<TunSettings>(serde_json::json!({
                forbidden: "renderer-controlled"
            }))
            .is_err());
        }
    }

    #[test]
    fn settings_map_to_mihomo_fields_without_changing_enable_or_leaking_app_settings() {
        let settings: TunSettings = serde_json::from_value(json!({
            "stack": "system",
            "autoRoute": false,
            "autoRedirect": true,
            "autoDetectInterface": false,
            "dnsHijack": ["any:53"],
            "device": "utun42",
            "mtu": 1400,
            "strictRoute": true,
            "gso": true,
            "gsoMaxSize": 65536,
            "udpTimeout": 60,
            "endpointIndependentNat": true,
            "routeAddressSet": ["private"],
            "routeExcludeAddressSet": ["local"],
            "routeAddress": ["0.0.0.0/1"],
            "routeExcludeAddress": ["192.168.0.0/16"],
            "includeInterface": ["en0"],
            "excludeInterface": ["utun0"],
            "autoSetDNS": false
        }))
        .unwrap();
        let candidate = controlled_with_tun_settings(
            json!({ "tun": { "enable": true, "existing": "kept" } }),
            &settings,
        )
        .unwrap();

        assert_eq!(candidate["tun"]["enable"], true);
        assert_eq!(candidate["tun"]["existing"], "kept");
        assert_eq!(candidate["tun"]["stack"], "system");
        assert_eq!(candidate["tun"]["auto-route"], false);
        assert_eq!(candidate["tun"]["auto-redirect"], true);
        assert_eq!(candidate["tun"]["auto-detect-interface"], false);
        assert_eq!(candidate["tun"]["dns-hijack"], json!(["any:53"]));
        assert_eq!(candidate["tun"]["device"], "utun42");
        assert_eq!(candidate["tun"]["mtu"], 1400);
        assert_eq!(candidate["tun"]["strict-route"], true);
        assert_eq!(candidate["tun"]["gso"], true);
        assert_eq!(candidate["tun"]["gso-max-size"], 65536);
        assert_eq!(candidate["tun"]["udp-timeout"], 60);
        assert_eq!(candidate["tun"]["endpoint-independent-nat"], true);
        assert_eq!(candidate["tun"]["route-address-set"], json!(["private"]));
        assert_eq!(
            candidate["tun"]["route-exclude-address-set"],
            json!(["local"])
        );
        assert_eq!(candidate["tun"]["route-address"], json!(["0.0.0.0/1"]));
        assert_eq!(
            candidate["tun"]["route-exclude-address"],
            json!(["192.168.0.0/16"])
        );
        assert_eq!(candidate["tun"]["include-interface"], json!(["en0"]));
        assert_eq!(candidate["tun"]["exclude-interface"], json!(["utun0"]));
        assert!(candidate["tun"].get("autoSetDNS").is_none());
    }

    #[tokio::test]
    async fn applying_settings_while_stopped_commits_runtime_and_both_config_domains() {
        let launcher_directory = tempfile::tempdir().unwrap();
        let launcher = FakePrivilegedLauncher::new(launcher_directory.path());
        let fixture = TransactionFixture::new(false, false, true, launcher).await;
        let state = TunCommandState::new(false, Arc::new(FakeAuthorizer::new(Ok(()))));
        let mihomo_events = Arc::new(StdMutex::new(Vec::new()));
        let app_events = Arc::new(StdMutex::new(Vec::new()));
        let settings = TunSettings {
            stack: Some(TunStack::Gvisor),
            mtu: Some(1400),
            auto_set_dns: Some(false),
            ..TunSettings::default()
        };

        let snapshot = state
            .apply_settings(
                &fixture.config,
                &fixture.profiles,
                &fixture.core,
                &settings,
                {
                    let events = mihomo_events.clone();
                    move |config| {
                        events.lock().unwrap().push(config);
                        Ok(())
                    }
                },
                {
                    let events = app_events.clone();
                    move |config| {
                        events.lock().unwrap().push(config);
                        Ok(())
                    }
                },
                |_, _, _| {},
            )
            .await
            .unwrap();

        let controlled = fixture.config.controlled_mihomo_config().unwrap();
        assert_eq!(controlled["tun"]["stack"], "gvisor");
        assert_eq!(controlled["tun"]["mtu"], 1400);
        assert_eq!(fixture.config.app_config().unwrap()["autoSetDNS"], false);
        assert_eq!(mihomo_events.lock().unwrap().as_slice(), &[controlled]);
        assert_eq!(app_events.lock().unwrap().len(), 1);
        assert_eq!(
            fixture.core.transaction_snapshot().await.unwrap().status,
            CoreStatus::Stopped
        );
        let runtime: Value =
            serde_yaml::from_str(&fs::read_to_string(fixture.core.runtime_config_path()).unwrap())
                .unwrap();
        assert_eq!(runtime["tun"]["stack"], "gvisor");
        assert!(!snapshot.desired_enabled);
        assert!(!snapshot.effective_enabled);
    }

    #[tokio::test]
    async fn applying_settings_to_effective_tun_uses_supervisor_reload() {
        let launcher_directory = tempfile::tempdir().unwrap();
        let launcher = FakePrivilegedLauncher::new(launcher_directory.path());
        let fixture = TransactionFixture::new(true, true, true, launcher.clone()).await;
        let state = TunCommandState::new(true, Arc::new(FakeAuthorizer::authorized()));

        let snapshot = state
            .apply_settings(
                &fixture.config,
                &fixture.profiles,
                &fixture.core,
                &TunSettings {
                    mtu: Some(1380),
                    ..TunSettings::default()
                },
                |_| Ok(()),
                |_| Ok(()),
                |_, _, _| {},
            )
            .await
            .unwrap();

        assert_eq!(
            fixture.config.controlled_mihomo_config().unwrap()["tun"]["mtu"],
            1380
        );
        assert!(snapshot.desired_enabled);
        assert!(snapshot.effective_enabled);
        let payloads = launcher.reload_payloads.lock().unwrap().clone();
        assert_eq!(payloads.len(), 1);
        let payload: Value = serde_yaml::from_str(&payloads[0]).unwrap();
        assert_eq!(payload["tun"]["mtu"], 1380);
        assert!(payload["secret"]
            .as_str()
            .is_some_and(|secret| !secret.is_empty()));
        drop(payloads);
        fixture.stop().await;
    }

    #[tokio::test]
    async fn settings_cas_conflict_rolls_back_and_preserves_concurrent_fields() {
        let launcher_directory = tempfile::tempdir().unwrap();
        let launcher = FakePrivilegedLauncher::new(launcher_directory.path());
        let fixture = TransactionFixture::new(false, false, true, launcher).await;
        let state = TunCommandState::new(false, Arc::new(FakeAuthorizer::new(Ok(()))));

        state
            .apply_settings(
                &fixture.config,
                &fixture.profiles,
                &fixture.core,
                &TunSettings {
                    mtu: Some(1390),
                    ..TunSettings::default()
                },
                |_| Ok(()),
                |_| Ok(()),
                |config, _, attempt| {
                    if attempt == 0 {
                        config
                            .patch_controlled_mihomo_config(json!({ "mode": "global" }))
                            .unwrap();
                    }
                },
            )
            .await
            .unwrap();

        let controlled = fixture.config.controlled_mihomo_config().unwrap();
        assert_eq!(controlled["mode"], "global");
        assert_eq!(controlled["tun"]["mtu"], 1390);
        let runtime: Value =
            serde_yaml::from_str(&fs::read_to_string(fixture.core.runtime_config_path()).unwrap())
                .unwrap();
        assert_eq!(runtime["mode"], "global");
        assert_eq!(runtime["tun"]["mtu"], 1390);
    }

    #[tokio::test]
    async fn settings_persistence_failure_restores_stopped_runtime() {
        let launcher_directory = tempfile::tempdir().unwrap();
        let launcher = FakePrivilegedLauncher::new(launcher_directory.path());
        let fixture = TransactionFixture::new(false, false, true, launcher).await;
        let state = TunCommandState::new(false, Arc::new(FakeAuthorizer::new(Ok(()))));
        fixture.config.app_config().unwrap();
        fixture
            .profiles
            .selected_runtime_config(&fixture.config)
            .unwrap();
        fixture.config.fail_next_atomic_write_for_test();

        let error = state
            .apply_settings(
                &fixture.config,
                &fixture.profiles,
                &fixture.core,
                &TunSettings {
                    mtu: Some(1370),
                    ..TunSettings::default()
                },
                |_| Ok(()),
                |_| Ok(()),
                |_, _, _| {},
            )
            .await
            .unwrap_err();

        assert_eq!(error.code, "configPersistenceFailed");
        assert_eq!(error.rollback_status, TunRollbackStatus::Succeeded);
        assert!(!error.uncertain);
        assert_ne!(
            fixture.config.controlled_mihomo_config().unwrap()["tun"]["mtu"],
            1370
        );
        assert!(!fixture.core.runtime_config_path().exists());
        assert_eq!(
            fixture.core.transaction_snapshot().await.unwrap().status,
            CoreStatus::Stopped
        );
    }

    #[tokio::test]
    async fn composite_config_rollback_failure_is_reported_after_runtime_restore() {
        let launcher_directory = tempfile::tempdir().unwrap();
        let launcher = FakePrivilegedLauncher::new(launcher_directory.path());
        let fixture = TransactionFixture::new(false, false, true, launcher).await;
        let state = TunCommandState::new(false, Arc::new(FakeAuthorizer::new(Ok(()))));
        fixture.config.app_config().unwrap();
        fixture
            .profiles
            .selected_runtime_config(&fixture.config)
            .unwrap();
        fixture.config.fail_atomic_write_attempts_for_test(&[2, 3]);

        let error = state
            .apply_settings(
                &fixture.config,
                &fixture.profiles,
                &fixture.core,
                &TunSettings {
                    mtu: Some(1371),
                    auto_set_dns: Some(false),
                    ..TunSettings::default()
                },
                |_| Ok(()),
                |_| Ok(()),
                |_, _, _| {},
            )
            .await
            .unwrap_err();

        assert_eq!(error.code, "rollbackFailed");
        assert_eq!(error.rollback_status, TunRollbackStatus::Failed);
        assert!(error.uncertain);
        assert_eq!(
            fixture.config.controlled_mihomo_config().unwrap()["tun"]["mtu"],
            1371
        );
        assert!(!fixture.core.runtime_config_path().exists());
        let snapshot = state.snapshot().await;
        assert_eq!(snapshot.transition_phase, TunTransitionPhase::Idle);
        assert_eq!(snapshot.last_error, Some(error));
    }

    #[tokio::test]
    async fn app_only_dns_preference_does_not_reload_the_core() {
        let launcher_directory = tempfile::tempdir().unwrap();
        let launcher = FakePrivilegedLauncher::new(launcher_directory.path());
        let fixture = TransactionFixture::new(true, true, true, launcher.clone()).await;
        let state = TunCommandState::new(true, Arc::new(FakeAuthorizer::authorized()));
        let app_events = AtomicUsize::new(0);

        let snapshot = state
            .apply_settings(
                &fixture.config,
                &fixture.profiles,
                &fixture.core,
                &TunSettings {
                    auto_set_dns: Some(false),
                    ..TunSettings::default()
                },
                |_| panic!("app-only settings unexpectedly published Mihomo config"),
                |_| {
                    app_events.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                },
                |_, _, _| {},
            )
            .await
            .unwrap();

        assert_eq!(fixture.config.app_config().unwrap()["autoSetDNS"], false);
        assert_eq!(app_events.load(Ordering::SeqCst), 1);
        assert!(launcher.reload_payloads.lock().unwrap().is_empty());
        assert!(snapshot.effective_enabled);
        fixture.stop().await;
    }

    #[tokio::test]
    async fn settings_event_failure_is_reported_after_commit() {
        let launcher_directory = tempfile::tempdir().unwrap();
        let launcher = FakePrivilegedLauncher::new(launcher_directory.path());
        let fixture = TransactionFixture::new(false, false, true, launcher).await;
        let state = TunCommandState::new(false, Arc::new(FakeAuthorizer::new(Ok(()))));

        let error = state
            .apply_settings(
                &fixture.config,
                &fixture.profiles,
                &fixture.core,
                &TunSettings {
                    mtu: Some(1360),
                    ..TunSettings::default()
                },
                |_| Err("fake Mihomo event channel closed".into()),
                |_| Ok(()),
                |_, _, _| {},
            )
            .await
            .unwrap_err();

        assert_eq!(error.code, "committedButNotPublished");
        assert_eq!(
            fixture.config.controlled_mihomo_config().unwrap()["tun"]["mtu"],
            1360
        );
        assert_eq!(state.snapshot().await.last_error, Some(error));
    }

    #[test]
    fn command_registration_contract_is_fixed() {
        assert_eq!(
            REGISTERED_TUN_COMMANDS,
            [
                "get_tun_state",
                "authorize_tun_session",
                "set_tun_enabled",
                "apply_tun_settings",
                "recover_tun_on_webview_ready"
            ]
        );
        let source = include_str!("commands.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap();
        assert!(source.contains("    enable: bool,"));
        assert!(source.contains("    settings: TunSettings,"));
        assert!(!source.contains("    _enable: bool,"));
        assert!(!source.contains("    _settings: TunSettings,"));
    }

    #[test]
    fn command_errors_are_structured_for_tauri_serialization() {
        assert_eq!(
            serde_json::to_value(TunCommandError::transaction_unavailable("settings")).unwrap(),
            serde_json::json!({
                "code": "transactionUnavailable",
                "message": "TUN settings is unavailable until the transactional configuration path is initialized",
                "rollbackStatus": "notAttempted",
                "uncertain": false
            })
        );
    }

    #[tokio::test]
    async fn authorization_success_updates_the_snapshot() {
        let state = TunCommandState::new(false, Arc::new(FakeAuthorizer::new(Ok(()))));
        let snapshot = state.authorize_session().await.unwrap();
        assert_eq!(
            snapshot.authorization_state,
            TunAuthorizationState::Authorized
        );
        assert_eq!(snapshot.transition_phase, TunTransitionPhase::Idle);
        assert_eq!(snapshot.last_error, None);
    }

    #[tokio::test]
    async fn authorization_cancellation_is_typed_and_visible_in_state() {
        let state = TunCommandState::new(
            true,
            Arc::new(FakeAuthorizer::new(Err(AuthorizationError::Cancelled))),
        );
        let error = state.authorize_session().await.unwrap_err();
        assert_eq!(error.code, "authorizationCancelled");
        let snapshot = state.snapshot().await;
        assert!(snapshot.desired_enabled);
        assert!(!snapshot.effective_enabled);
        assert_eq!(
            snapshot.authorization_state,
            TunAuthorizationState::Cancelled
        );
        assert_eq!(snapshot.last_error, Some(error));
    }

    #[tokio::test]
    async fn authorization_failure_is_typed_and_visible_in_state() {
        let state = TunCommandState::new(
            false,
            Arc::new(FakeAuthorizer::new(Err(AuthorizationError::Handshake(
                "bad peer".into(),
            )))),
        );
        let error = state.authorize_session().await.unwrap_err();
        assert_eq!(error.code, "authorizationHandshakeFailed");
        assert_eq!(
            state.snapshot().await.authorization_state,
            TunAuthorizationState::Failed
        );
    }

    #[tokio::test]
    async fn state_read_downgrades_a_dead_authorized_session_without_prompting() {
        let authorizer = Arc::new(FakeAuthorizer::new(Ok(())));
        let state = TunCommandState::new(false, authorizer.clone());
        state.authorize_session().await.unwrap();
        authorizer.authorized.store(false, Ordering::SeqCst);

        let snapshot = state.snapshot().await;

        assert_eq!(
            snapshot.authorization_state,
            TunAuthorizationState::AuthorizationLost
        );
        assert_eq!(snapshot.last_error.unwrap().code, "authorizationLost");
    }

    #[tokio::test]
    async fn state_read_discovers_a_live_session_created_by_the_core() {
        let authorizer = Arc::new(FakeAuthorizer::new(Ok(())));
        authorizer.authorized.store(true, Ordering::SeqCst);
        let state = TunCommandState::new(false, authorizer);

        let snapshot = state.snapshot().await;

        assert_eq!(
            snapshot.authorization_state,
            TunAuthorizationState::Authorized
        );
    }

    #[tokio::test]
    async fn authoritative_read_refreshes_desired_and_effective_state() {
        let state = TunCommandState::new(false, Arc::new(FakeAuthorizer::new(Ok(()))));

        let snapshot = state.authoritative_snapshot(true, true).await;

        assert!(snapshot.desired_enabled);
        assert!(snapshot.effective_enabled);
    }

    #[tokio::test]
    async fn enabling_commits_tun_and_dns_before_publishing_the_event() {
        let launcher_directory = tempfile::tempdir().unwrap();
        let launcher = FakePrivilegedLauncher::new(launcher_directory.path());
        let fixture = TransactionFixture::new(false, true, false, launcher).await;
        let state = TunCommandState::new(false, Arc::new(FakeAuthorizer::new(Ok(()))));
        let published = Arc::new(StdMutex::new(Vec::new()));

        let snapshot = state
            .set_enabled(
                &fixture.config,
                &fixture.profiles,
                &fixture.core,
                true,
                {
                    let published = published.clone();
                    let config = fixture.config.clone();
                    move |payload| {
                        assert_eq!(config.controlled_mihomo_config().unwrap(), payload);
                        published.lock().unwrap().push(payload);
                        Ok(())
                    }
                },
                |_, _, _| {},
            )
            .await
            .unwrap();

        let committed = fixture.config.controlled_mihomo_config().unwrap();
        assert_eq!(committed["tun"]["enable"], true);
        assert_eq!(committed["dns"]["enable"], true);
        assert!(snapshot.desired_enabled);
        assert!(snapshot.effective_enabled);
        assert_eq!(published.lock().unwrap().as_slice(), &[committed]);
        fixture.stop().await;
    }

    #[tokio::test]
    async fn disabling_switches_to_direct_without_disabling_dns_or_authorization() {
        let launcher_directory = tempfile::tempdir().unwrap();
        let launcher = FakePrivilegedLauncher::new(launcher_directory.path());
        let fixture = TransactionFixture::new(true, true, true, launcher).await;
        let authorizer = Arc::new(FakeAuthorizer::authorized());
        let state = TunCommandState::new(true, authorizer.clone());

        let snapshot = state
            .set_enabled(
                &fixture.config,
                &fixture.profiles,
                &fixture.core,
                false,
                |_| Ok(()),
                |_, _, _| {},
            )
            .await
            .unwrap();

        let committed = fixture.config.controlled_mihomo_config().unwrap();
        assert_eq!(committed["tun"]["enable"], false);
        assert_eq!(committed["dns"]["enable"], true);
        assert!(!snapshot.desired_enabled);
        assert!(!snapshot.effective_enabled);
        assert_eq!(
            snapshot.authorization_state,
            TunAuthorizationState::Authorized
        );
        assert!(authorizer.authorized.load(Ordering::SeqCst));
        fixture.stop().await;
    }

    #[tokio::test]
    async fn cancelled_enable_keeps_configuration_and_core_unchanged() {
        let launcher_directory = tempfile::tempdir().unwrap();
        let launcher = FakePrivilegedLauncher::new(launcher_directory.path());
        let fixture = TransactionFixture::new(false, true, false, launcher).await;
        let before = fixture.config.controlled_mihomo_config().unwrap();
        let state = TunCommandState::new(
            false,
            Arc::new(FakeAuthorizer::new(Err(AuthorizationError::Cancelled))),
        );
        let publishes = AtomicUsize::new(0);

        let error = state
            .set_enabled(
                &fixture.config,
                &fixture.profiles,
                &fixture.core,
                true,
                |_| {
                    publishes.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                },
                |_, _, _| {},
            )
            .await
            .unwrap_err();

        assert_eq!(error.code, "authorizationCancelled");
        assert_eq!(fixture.config.controlled_mihomo_config().unwrap(), before);
        assert!(!fixture.core.tun_effective_enabled().await.unwrap());
        assert_eq!(
            fixture.core.transaction_snapshot().await.unwrap().status,
            CoreStatus::Running
        );
        assert_eq!(publishes.load(Ordering::SeqCst), 0);
        fixture.stop().await;
    }

    #[tokio::test]
    async fn persistence_failure_rolls_runtime_back_before_returning() {
        let launcher_directory = tempfile::tempdir().unwrap();
        let launcher = FakePrivilegedLauncher::new(launcher_directory.path());
        let fixture = TransactionFixture::new(false, true, false, launcher).await;
        let state = TunCommandState::new(false, Arc::new(FakeAuthorizer::new(Ok(()))));
        let publishes = AtomicUsize::new(0);
        fixture.config.fail_next_atomic_write_for_test();

        let error = state
            .set_enabled(
                &fixture.config,
                &fixture.profiles,
                &fixture.core,
                true,
                |_| {
                    publishes.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                },
                |_, _, _| {},
            )
            .await
            .unwrap_err();

        assert_eq!(error.code, "configPersistenceFailed");
        assert_eq!(error.rollback_status, TunRollbackStatus::Succeeded);
        assert!(!error.uncertain);
        assert!(!controlled_tun_enabled(
            &fixture.config.controlled_mihomo_config().unwrap()
        ));
        assert!(!fixture.core.tun_effective_enabled().await.unwrap());
        assert_eq!(
            fixture.core.transaction_snapshot().await.unwrap().status,
            CoreStatus::Running
        );
        assert_eq!(publishes.load(Ordering::SeqCst), 0);
        fixture.stop().await;
    }

    #[tokio::test]
    async fn no_op_disable_refreshes_the_shared_authorization_state() {
        let launcher_directory = tempfile::tempdir().unwrap();
        let launcher = FakePrivilegedLauncher::new(launcher_directory.path());
        let fixture = TransactionFixture::new(false, true, true, launcher).await;
        let state = TunCommandState::new(false, Arc::new(FakeAuthorizer::authorized()));

        let snapshot = state
            .set_enabled(
                &fixture.config,
                &fixture.profiles,
                &fixture.core,
                false,
                |_| Ok(()),
                |_, _, _| {},
            )
            .await
            .unwrap();

        assert_eq!(
            snapshot.authorization_state,
            TunAuthorizationState::Authorized
        );
        assert!(!snapshot.desired_enabled);
        assert!(!snapshot.effective_enabled);
        fixture.stop().await;
    }

    #[tokio::test]
    async fn cas_conflict_rolls_back_recomputes_and_preserves_concurrent_fields() {
        let launcher_directory = tempfile::tempdir().unwrap();
        let launcher = FakePrivilegedLauncher::new(launcher_directory.path());
        let fixture = TransactionFixture::new(false, true, false, launcher).await;
        let state = TunCommandState::new(false, Arc::new(FakeAuthorizer::new(Ok(()))));
        let publishes = AtomicUsize::new(0);

        let snapshot = state
            .set_enabled(
                &fixture.config,
                &fixture.profiles,
                &fixture.core,
                true,
                |_| {
                    publishes.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                },
                |config, _, attempt| {
                    if attempt == 0 {
                        config
                            .patch_controlled_mihomo_config(json!({ "mode": "global" }))
                            .unwrap();
                    }
                },
            )
            .await
            .unwrap();

        let committed = fixture.config.controlled_mihomo_config().unwrap();
        assert_eq!(committed["mode"], "global");
        assert_eq!(committed["tun"]["enable"], true);
        assert_eq!(committed["dns"]["enable"], true);
        assert!(snapshot.effective_enabled);
        assert_eq!(publishes.load(Ordering::SeqCst), 1);
        fixture.stop().await;
    }

    #[tokio::test]
    async fn failed_rollback_reports_uncertain_core_snapshot() {
        let launcher_directory = tempfile::tempdir().unwrap();
        let launcher = FakePrivilegedLauncher::new(launcher_directory.path());
        let fixture = TransactionFixture::new(false, true, false, launcher).await;
        let state = TunCommandState::new(false, Arc::new(FakeAuthorizer::new(Ok(()))));

        let error = state
            .set_enabled(
                &fixture.config,
                &fixture.profiles,
                &fixture.core,
                true,
                |_| Ok(()),
                |config, core, attempt| {
                    if attempt == 0 {
                        config
                            .patch_controlled_mihomo_config(json!({
                                "concurrent-marker": "preserved"
                            }))
                            .unwrap();
                        core.force_health_failures_for_test(usize::MAX);
                    }
                },
            )
            .await
            .unwrap_err();

        assert_eq!(error.code, "rollbackFailed");
        assert_eq!(error.rollback_status, TunRollbackStatus::Failed);
        assert!(error.uncertain);
        assert_eq!(
            error.core_snapshot.as_ref().unwrap().status,
            CoreStatus::Failed
        );
        assert_eq!(
            fixture.config.controlled_mihomo_config().unwrap()["concurrent-marker"],
            "preserved"
        );
        assert!(!controlled_tun_enabled(
            &fixture.config.controlled_mihomo_config().unwrap()
        ));
        fixture.stop().await;
    }

    #[tokio::test]
    async fn permission_denial_restores_direct_and_keeps_desired_disabled() {
        let launcher_directory = tempfile::tempdir().unwrap();
        let launcher = FakePrivilegedLauncher::denying(launcher_directory.path());
        let fixture = TransactionFixture::new(false, true, true, launcher.clone()).await;
        let state = TunCommandState::new(false, Arc::new(FakeAuthorizer::new(Ok(()))));
        let publishes = AtomicUsize::new(0);

        let error = state
            .set_enabled(
                &fixture.config,
                &fixture.profiles,
                &fixture.core,
                true,
                |_| {
                    publishes.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                },
                |_, _, _| {},
            )
            .await
            .unwrap_err();

        assert_eq!(error.code, "permissionDenied");
        assert_eq!(error.rollback_status, TunRollbackStatus::Succeeded);
        assert_eq!(
            error.core_snapshot.as_ref().unwrap().status,
            CoreStatus::Running
        );
        assert_eq!(error.rollback_status, TunRollbackStatus::Succeeded);
        assert!(!error.uncertain);
        assert!(!controlled_tun_enabled(
            &fixture.config.controlled_mihomo_config().unwrap()
        ));
        assert!(!fixture.core.tun_effective_enabled().await.unwrap());
        assert_eq!(
            fixture.core.transaction_snapshot().await.unwrap().status,
            CoreStatus::Running
        );
        assert_eq!(launcher.payloads.lock().unwrap().len(), 1);
        assert_eq!(publishes.load(Ordering::SeqCst), 0);
        fixture.stop().await;
    }

    #[tokio::test]
    async fn enabling_while_stopped_commits_desired_state_without_starting_core() {
        let launcher_directory = tempfile::tempdir().unwrap();
        let launcher = FakePrivilegedLauncher::new(launcher_directory.path());
        let fixture = TransactionFixture::new(false, false, false, launcher).await;
        let state = TunCommandState::new(false, Arc::new(FakeAuthorizer::new(Ok(()))));

        let snapshot = state
            .set_enabled(
                &fixture.config,
                &fixture.profiles,
                &fixture.core,
                true,
                |_| Ok(()),
                |_, _, _| {},
            )
            .await
            .unwrap();

        assert!(snapshot.desired_enabled);
        assert!(!snapshot.effective_enabled);
        assert_eq!(
            fixture.core.transaction_snapshot().await.unwrap().status,
            CoreStatus::Stopped
        );
        assert!(controlled_tun_enabled(
            &fixture.config.controlled_mihomo_config().unwrap()
        ));
        let runtime: Value =
            serde_yaml::from_str(&fs::read_to_string(fixture.core.runtime_config_path()).unwrap())
                .unwrap();
        assert!(controlled_tun_enabled(&runtime));
    }

    #[tokio::test]
    async fn event_failure_is_reported_after_configuration_and_core_commit() {
        let launcher_directory = tempfile::tempdir().unwrap();
        let launcher = FakePrivilegedLauncher::new(launcher_directory.path());
        let fixture = TransactionFixture::new(false, true, false, launcher).await;
        let state = TunCommandState::new(false, Arc::new(FakeAuthorizer::new(Ok(()))));

        let error = state
            .set_enabled(
                &fixture.config,
                &fixture.profiles,
                &fixture.core,
                true,
                |_| Err("fake event channel closed".into()),
                |_, _, _| {},
            )
            .await
            .unwrap_err();

        assert_eq!(error.code, "committedButNotPublished");
        assert!(controlled_tun_enabled(
            &fixture.config.controlled_mihomo_config().unwrap()
        ));
        assert!(fixture.core.tun_effective_enabled().await.unwrap());
        let snapshot = state.snapshot().await;
        assert!(snapshot.desired_enabled);
        assert!(snapshot.effective_enabled);
        assert_eq!(snapshot.last_error, Some(error));
        fixture.stop().await;
    }

    #[tokio::test]
    async fn config_read_failure_retains_cached_desired_state_and_marks_uncertain() {
        let launcher_directory = tempfile::tempdir().unwrap();
        let launcher = FakePrivilegedLauncher::new(launcher_directory.path());
        let fixture = TransactionFixture::new(false, false, false, launcher).await;
        let state = TunCommandState::new(true, Arc::new(FakeAuthorizer::new(Ok(()))));
        fs::write(
            fixture.config_root.join("config/mihomo.yaml"),
            "tun: [invalid",
        )
        .unwrap();

        let error = state
            .set_enabled(
                &fixture.config,
                &fixture.profiles,
                &fixture.core,
                true,
                |_| Ok(()),
                |_, _, _| {},
            )
            .await
            .unwrap_err();

        assert_eq!(error.code, "configReadFailed");
        assert!(error.uncertain);
        assert!(error.message.contains("last known value was retained"));
        assert!(state.snapshot.lock().await.desired_enabled);
        assert_eq!(state.snapshot.lock().await.last_error, Some(error));
    }

    #[tokio::test]
    async fn concurrent_set_enabled_operations_do_not_overlap() {
        let launcher_directory = tempfile::tempdir().unwrap();
        let launcher = FakePrivilegedLauncher::new(launcher_directory.path());
        let fixture = TransactionFixture::new(false, true, false, launcher).await;
        let authorizer = Arc::new(BlockingAuthorizer::new());
        let state = Arc::new(TunCommandState::new(false, authorizer.clone()));
        let events = Arc::new(StdMutex::new(Vec::new()));
        let started = authorizer.started.notified();

        let first = tokio::spawn({
            let state = state.clone();
            let config = fixture.config.clone();
            let profiles = fixture.profiles.clone();
            let core = fixture.core.clone();
            let events = events.clone();
            async move {
                state
                    .set_enabled(
                        &config,
                        &profiles,
                        &core,
                        true,
                        move |payload| {
                            events
                                .lock()
                                .unwrap()
                                .push(controlled_tun_enabled(&payload));
                            Ok(())
                        },
                        |_, _, _| {},
                    )
                    .await
            }
        });
        timeout(Duration::from_secs(1), started)
            .await
            .expect("first enable did not reach authorization");
        let second = tokio::spawn({
            let state = state.clone();
            let config = fixture.config.clone();
            let profiles = fixture.profiles.clone();
            let core = fixture.core.clone();
            let events = events.clone();
            async move {
                state
                    .set_enabled(
                        &config,
                        &profiles,
                        &core,
                        false,
                        move |payload| {
                            events
                                .lock()
                                .unwrap()
                                .push(controlled_tun_enabled(&payload));
                            Ok(())
                        },
                        |_, _, _| {},
                    )
                    .await
            }
        });

        sleep(Duration::from_millis(25)).await;
        assert!(!second.is_finished());
        assert!(!controlled_tun_enabled(
            &fixture.config.controlled_mihomo_config().unwrap()
        ));
        authorizer.resume.notify_one();
        first.await.unwrap().unwrap();
        let final_state = second.await.unwrap().unwrap();

        assert!(!final_state.desired_enabled);
        assert!(!final_state.effective_enabled);
        assert_eq!(events.lock().unwrap().as_slice(), &[true, false]);
        fixture.stop().await;
    }

    #[tokio::test]
    async fn mutating_operations_are_serialized() {
        let authorizer = Arc::new(FakeAuthorizer::new(Ok(())));
        let state = Arc::new(TunCommandState::new(false, authorizer.clone()));
        let first = tokio::spawn({
            let state = state.clone();
            async move { state.authorize_session().await }
        });
        let second = tokio::spawn({
            let state = state.clone();
            async move { state.authorize_session().await }
        });
        first.await.unwrap().unwrap();
        second.await.unwrap().unwrap();
        assert_eq!(authorizer.max_active.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn startup_recovery_starts_direct_without_authorization_when_tun_is_disabled() {
        let launcher_directory = tempfile::tempdir().unwrap();
        let fixture = TransactionFixture::new(
            false,
            false,
            true,
            FakePrivilegedLauncher::new(launcher_directory.path()),
        )
        .await;
        let authorizer = Arc::new(FakeAuthorizer::new(Ok(())));
        let state = TunCommandState::new(false, authorizer.clone());

        let snapshot = state
            .recover_on_webview_ready(
                &fixture.migration,
                &fixture.config,
                &fixture.profiles,
                &fixture.core,
                |_| Ok(()),
                |_, _| {},
            )
            .await
            .unwrap();

        assert!(!snapshot.desired_enabled);
        assert!(!snapshot.effective_enabled);
        assert_eq!(authorizer.calls.load(Ordering::SeqCst), 0);
        assert_eq!(
            fixture.core.transaction_snapshot().await.unwrap().status,
            CoreStatus::Running
        );
        fixture.stop().await;
    }

    #[tokio::test]
    async fn startup_recovery_authorizes_and_starts_privileged_core() {
        let launcher_directory = tempfile::tempdir().unwrap();
        let launcher = FakePrivilegedLauncher::new(launcher_directory.path());
        let fixture = TransactionFixture::new(true, false, true, launcher.clone()).await;
        let authorizer = Arc::new(FakeAuthorizer::new(Ok(())));
        let state = TunCommandState::new(false, authorizer.clone());

        let snapshot = state
            .recover_on_webview_ready(
                &fixture.migration,
                &fixture.config,
                &fixture.profiles,
                &fixture.core,
                |_| Ok(()),
                |_, _| {},
            )
            .await
            .unwrap();

        assert!(snapshot.desired_enabled);
        assert!(snapshot.effective_enabled);
        assert_eq!(
            snapshot.authorization_state,
            TunAuthorizationState::Authorized
        );
        assert_eq!(authorizer.calls.load(Ordering::SeqCst), 1);
        assert_eq!(launcher.payloads.lock().unwrap().len(), 1);
        fixture.stop().await;
    }

    #[tokio::test]
    async fn startup_permission_denial_commits_disabled_and_falls_back_to_direct() {
        let launcher_directory = tempfile::tempdir().unwrap();
        let fixture = TransactionFixture::new(
            true,
            false,
            true,
            FakePrivilegedLauncher::denying(launcher_directory.path()),
        )
        .await;
        let authorizer = Arc::new(FakeAuthorizer::new(Ok(())));
        let state = TunCommandState::new(false, authorizer.clone());

        let error = state
            .recover_on_webview_ready(
                &fixture.migration,
                &fixture.config,
                &fixture.profiles,
                &fixture.core,
                |_| Ok(()),
                |_, _| {},
            )
            .await
            .unwrap_err();

        assert_eq!(error.code, "permissionDenied");
        assert!(!controlled_tun_enabled(
            &fixture.config.controlled_mihomo_config().unwrap()
        ));
        assert_eq!(
            fixture.core.transaction_snapshot().await.unwrap().status,
            CoreStatus::Running
        );
        assert!(!fixture.core.tun_effective_enabled().await.unwrap());
        let snapshot = state.snapshot().await;
        assert!(!snapshot.desired_enabled);
        assert!(!snapshot.effective_enabled);
        assert_eq!(
            snapshot.authorization_state,
            TunAuthorizationState::Authorized
        );
        assert_eq!(snapshot.last_error, Some(error));
        assert_eq!(authorizer.calls.load(Ordering::SeqCst), 1);
        fixture.stop().await;
    }

    #[tokio::test]
    async fn cancelled_startup_recovery_commits_disabled_and_starts_direct() {
        let launcher_directory = tempfile::tempdir().unwrap();
        let fixture = TransactionFixture::new(
            true,
            false,
            true,
            FakePrivilegedLauncher::new(launcher_directory.path()),
        )
        .await;
        let authorizer = Arc::new(FakeAuthorizer::new(Err(AuthorizationError::Cancelled)));
        let state = TunCommandState::new(false, authorizer);
        let published = Arc::new(StdMutex::new(Vec::new()));

        let error = state
            .recover_on_webview_ready(
                &fixture.migration,
                &fixture.config,
                &fixture.profiles,
                &fixture.core,
                {
                    let published = published.clone();
                    move |config| {
                        published.lock().unwrap().push(config);
                        Ok(())
                    }
                },
                |_, _| {},
            )
            .await
            .unwrap_err();

        assert_eq!(error.code, "authorizationCancelled");
        assert!(!controlled_tun_enabled(
            &fixture.config.controlled_mihomo_config().unwrap()
        ));
        assert_eq!(
            fixture.core.transaction_snapshot().await.unwrap().status,
            CoreStatus::Running
        );
        assert!(!fixture.core.tun_effective_enabled().await.unwrap());
        let snapshot = state.snapshot().await;
        assert!(!snapshot.desired_enabled);
        assert!(!snapshot.effective_enabled);
        assert_eq!(
            snapshot.authorization_state,
            TunAuthorizationState::Cancelled
        );
        assert_eq!(published.lock().unwrap().len(), 1);
        fixture.stop().await;
    }

    #[tokio::test]
    async fn cancelled_startup_recovery_retries_cas_and_preserves_concurrent_fields() {
        let launcher_directory = tempfile::tempdir().unwrap();
        let fixture = TransactionFixture::new(
            true,
            false,
            true,
            FakePrivilegedLauncher::new(launcher_directory.path()),
        )
        .await;
        let state = TunCommandState::new(
            false,
            Arc::new(FakeAuthorizer::new(Err(AuthorizationError::Cancelled))),
        );

        let error = state
            .recover_on_webview_ready(
                &fixture.migration,
                &fixture.config,
                &fixture.profiles,
                &fixture.core,
                |_| Ok(()),
                |config, attempt| {
                    if attempt == 0 {
                        config
                            .patch_controlled_mihomo_config(json!({ "mixed-port": 7899 }))
                            .unwrap();
                    }
                },
            )
            .await
            .unwrap_err();

        assert_eq!(error.code, "authorizationCancelled");
        let committed = fixture.config.controlled_mihomo_config().unwrap();
        assert_eq!(committed["mixed-port"], 7899);
        assert!(!controlled_tun_enabled(&committed));
        assert!(!fixture.core.tun_effective_enabled().await.unwrap());
        fixture.stop().await;
    }

    #[tokio::test]
    async fn concurrent_startup_ready_calls_authorize_only_once() {
        let launcher_directory = tempfile::tempdir().unwrap();
        let fixture = TransactionFixture::new(
            true,
            false,
            true,
            FakePrivilegedLauncher::new(launcher_directory.path()),
        )
        .await;
        let authorizer = Arc::new(FakeAuthorizer::new(Ok(())));
        let state = Arc::new(TunCommandState::new(false, authorizer.clone()));

        let recover = |state: Arc<TunCommandState>| {
            let migration = fixture.migration.clone();
            let config = fixture.config.clone();
            let profiles = fixture.profiles.clone();
            let core = fixture.core.clone();
            tokio::spawn(async move {
                state
                    .recover_on_webview_ready(
                        &migration,
                        &config,
                        &profiles,
                        &core,
                        |_| Ok(()),
                        |_, _| {},
                    )
                    .await
            })
        };
        let first = recover(state.clone());
        let second = recover(state);

        first.await.unwrap().unwrap();
        second.await.unwrap().unwrap();
        assert_eq!(authorizer.calls.load(Ordering::SeqCst), 1);
        fixture.stop().await;
    }

    #[tokio::test]
    async fn migration_requirement_defers_startup_before_authorization() {
        let launcher_directory = tempfile::tempdir().unwrap();
        let fixture = TransactionFixture::new(
            true,
            false,
            true,
            FakePrivilegedLauncher::new(launcher_directory.path()),
        )
        .await;
        let home = tempfile::tempdir().unwrap();
        let legacy = home.path().join("Library/Application Support/Clash Party");
        fs::create_dir_all(&legacy).unwrap();
        fs::write(legacy.join("config.yaml"), "appTheme: migrated\n").unwrap();
        let migration =
            LegacyMigrationState::new(fixture.config_root.clone(), home.path().into()).unwrap();
        let authorizer = Arc::new(FakeAuthorizer::new(Ok(())));
        let state = TunCommandState::new(false, authorizer.clone());

        let error = state
            .recover_on_webview_ready(
                &migration,
                &fixture.config,
                &fixture.profiles,
                &fixture.core,
                |_| Ok(()),
                |_, _| {},
            )
            .await
            .unwrap_err();

        assert_eq!(error.code, "migrationRequired");
        assert_eq!(authorizer.calls.load(Ordering::SeqCst), 0);
        assert_eq!(
            fixture.core.transaction_snapshot().await.unwrap().status,
            CoreStatus::Stopped
        );
        let snapshot = state.snapshot.lock().await.clone();
        assert!(!snapshot.desired_enabled);
        assert!(!snapshot.effective_enabled);
    }

    #[tokio::test]
    async fn unresolved_migration_does_not_initialize_config_or_touch_profile_journal() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("target");
        let home = directory.path().join("home");
        let legacy = home.join("Library/Application Support/Clash Party");
        fs::create_dir_all(&legacy).unwrap();
        fs::write(legacy.join("config.yaml"), "appTheme: migrated\n").unwrap();
        let migration = LegacyMigrationState::new(target.clone(), home).unwrap();
        let config = ConfigState::new_with_migration_gate(target.clone(), migration.config_gate());
        let profiles = ProfileState::new(target.clone());
        fs::create_dir_all(&target).unwrap();
        let journal = target.join(".profile-transaction.yaml");
        fs::write(&journal, "must remain untouched\n").unwrap();
        let core = CoreState::for_test(
            directory.path().join("core-root"),
            directory.path().join("unused-sidecar"),
        );
        let authorizer = Arc::new(FakeAuthorizer::new(Ok(())));
        let state = TunCommandState::new(false, authorizer.clone());

        let error = state
            .recover_on_webview_ready(&migration, &config, &profiles, &core, |_| Ok(()), |_, _| {})
            .await
            .unwrap_err();

        assert_eq!(error.code, "migrationRequired");
        assert!(!target.join("config/mihomo.yaml").exists());
        assert_eq!(
            fs::read_to_string(journal).unwrap(),
            "must remain untouched\n"
        );
        assert_eq!(authorizer.calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn startup_state_exposes_desired_without_claiming_effective_during_authorization() {
        let launcher_directory = tempfile::tempdir().unwrap();
        let fixture = TransactionFixture::new(
            true,
            false,
            true,
            FakePrivilegedLauncher::new(launcher_directory.path()),
        )
        .await;
        let authorizer = Arc::new(BlockingAuthorizer::new());
        let state = Arc::new(TunCommandState::new(false, authorizer.clone()));
        let started = authorizer.started.notified();
        let recovery = tokio::spawn({
            let state = state.clone();
            let migration = fixture.migration.clone();
            let config = fixture.config.clone();
            let profiles = fixture.profiles.clone();
            let core = fixture.core.clone();
            async move {
                state
                    .recover_on_webview_ready(
                        &migration,
                        &config,
                        &profiles,
                        &core,
                        |_| Ok(()),
                        |_, _| {},
                    )
                    .await
            }
        });
        timeout(Duration::from_secs(1), started)
            .await
            .expect("startup recovery did not reach authorization");

        let snapshot = state.snapshot.lock().await.clone();
        assert!(snapshot.desired_enabled);
        assert!(!snapshot.effective_enabled);
        assert_eq!(
            snapshot.authorization_state,
            TunAuthorizationState::Authorizing
        );
        assert_eq!(snapshot.transition_phase, TunTransitionPhase::Authorizing);

        authorizer.resume.notify_one();
        recovery.await.unwrap().unwrap();
        fixture.stop().await;
    }

    #[tokio::test]
    async fn failed_authorization_remains_retryable() {
        let launcher_directory = tempfile::tempdir().unwrap();
        let fixture = TransactionFixture::new(
            true,
            false,
            true,
            FakePrivilegedLauncher::new(launcher_directory.path()),
        )
        .await;
        let authorizer = Arc::new(FakeAuthorizer::new(Err(AuthorizationError::TimedOut)));
        let state = TunCommandState::new(false, authorizer.clone());

        let first = state
            .recover_on_webview_ready(
                &fixture.migration,
                &fixture.config,
                &fixture.profiles,
                &fixture.core,
                |_| Ok(()),
                |_, _| {},
            )
            .await
            .unwrap_err();
        assert_eq!(first.code, "authorizationTimedOut");
        assert!(controlled_tun_enabled(
            &fixture.config.controlled_mihomo_config().unwrap()
        ));
        assert!(!fixture.core.tun_effective_enabled().await.unwrap());

        let retried = state
            .recover_on_webview_ready(
                &fixture.migration,
                &fixture.config,
                &fixture.profiles,
                &fixture.core,
                |_| Ok(()),
                |_, _| {},
            )
            .await
            .unwrap();
        assert!(retried.desired_enabled);
        assert!(retried.effective_enabled);
        assert_eq!(authorizer.calls.load(Ordering::SeqCst), 2);
        fixture.stop().await;
    }

    #[tokio::test]
    async fn cancelled_direct_fallback_failure_retries_without_authorizing_again() {
        let launcher_directory = tempfile::tempdir().unwrap();
        let fixture = TransactionFixture::new(
            true,
            false,
            true,
            FakePrivilegedLauncher::new(launcher_directory.path()),
        )
        .await;
        fs::remove_file(&fixture.sidecar).unwrap();
        let authorizer = Arc::new(FakeAuthorizer::new(Err(AuthorizationError::Cancelled)));
        let state = TunCommandState::new(false, authorizer.clone());

        let first = state
            .recover_on_webview_ready(
                &fixture.migration,
                &fixture.config,
                &fixture.profiles,
                &fixture.core,
                |_| Ok(()),
                |_, _| {},
            )
            .await
            .unwrap_err();
        assert_eq!(first.code, "startupDirectFallbackFailed");
        assert!(!controlled_tun_enabled(
            &fixture.config.controlled_mihomo_config().unwrap()
        ));

        fs::write(
            &fixture.sidecar,
            "#!/bin/sh\nif [ \"$1\" = \"-t\" ]; then exit 0; fi\ntrap 'exit 0' TERM INT\nwhile :; do sleep 0.05; done\n",
        )
        .unwrap();
        fs::set_permissions(&fixture.sidecar, fs::Permissions::from_mode(0o755)).unwrap();
        let retried = state
            .recover_on_webview_ready(
                &fixture.migration,
                &fixture.config,
                &fixture.profiles,
                &fixture.core,
                |_| Ok(()),
                |_, _| {},
            )
            .await
            .unwrap();

        assert!(!retried.desired_enabled);
        assert!(!retried.effective_enabled);
        assert_eq!(authorizer.calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            fixture.core.transaction_snapshot().await.unwrap().status,
            CoreStatus::Running
        );
        fixture.stop().await;
    }

    #[test]
    fn startup_recovery_rejects_non_main_windows() {
        assert!(validate_recovery_window_label("main").is_ok());
        let error = validate_recovery_window_label("floating").unwrap_err();
        assert_eq!(error.code, "invalidRecoveryWindow");
    }

    #[tokio::test]
    async fn detached_startup_recovery_finishes_after_its_waiter_is_aborted() {
        let launcher_directory = tempfile::tempdir().unwrap();
        let fixture = TransactionFixture::new(
            true,
            false,
            true,
            FakePrivilegedLauncher::new(launcher_directory.path()),
        )
        .await;
        let authorizer = Arc::new(BlockingAuthorizer::new());
        let state = Arc::new(TunCommandState::new(false, authorizer.clone()));
        let started = authorizer.started.notified();
        let waiter = tokio::spawn({
            let state = state.clone();
            let migration = fixture.migration.clone();
            let config = fixture.config.clone();
            let profiles = fixture.profiles.clone();
            let core = fixture.core.clone();
            async move {
                await_detached_startup_recovery(async move {
                    state
                        .recover_on_webview_ready(
                            &migration,
                            &config,
                            &profiles,
                            &core,
                            |_| Ok(()),
                            |_, _| {},
                        )
                        .await
                })
                .await
            }
        });
        timeout(Duration::from_secs(1), started)
            .await
            .expect("detached recovery did not reach authorization");
        waiter.abort();
        assert!(waiter.await.unwrap_err().is_cancelled());

        authorizer.resume.notify_one();
        timeout(Duration::from_secs(2), async {
            loop {
                let snapshot = state.snapshot.lock().await.clone();
                if snapshot.transition_phase == TunTransitionPhase::Idle
                    && snapshot.desired_enabled
                    && snapshot.effective_enabled
                {
                    break;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("detached startup recovery did not finish");
        let snapshot = state.snapshot().await;
        assert!(snapshot.desired_enabled);
        assert!(snapshot.effective_enabled);
        assert_eq!(snapshot.transition_phase, TunTransitionPhase::Idle);
        fixture.stop().await;
    }

    #[tokio::test]
    async fn unavailable_transactions_fail_closed_without_changing_desired_or_effective() {
        let state = TunCommandState::new(true, Arc::new(FakeAuthorizer::new(Ok(()))));
        let error = state.unavailable("enable transition").await.unwrap_err();
        assert_eq!(error.code, "transactionUnavailable");
        let snapshot = state.snapshot().await;
        assert!(snapshot.desired_enabled);
        assert!(!snapshot.effective_enabled);
        assert_eq!(snapshot.last_error, Some(error));
    }
}
