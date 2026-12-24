#[cfg(windows)]
mod wininet;
use crate::{
    config::ConfigState,
    server::pac::{validate_pac_script, PacServer},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    future::Future,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex as StdMutex,
    },
};
#[cfg(target_os = "macos")]
use std::{pin::Pin, sync::Arc};
use tauri::{AppHandle, Emitter, Manager, State};
#[cfg(target_os = "macos")]
use tokio::{process::Command, time::timeout};
use tokio::{
    sync::{oneshot, Mutex},
    task::JoinHandle,
    time::{interval, Duration},
};
#[cfg(windows)]
use wininet::Mutation;
#[cfg(windows)]
pub(crate) use wininet::{watch_proxy_owner, PROXY_WATCH_ARG};

#[cfg(target_os = "macos")]
const NETWORK_SETUP_TIMEOUT: Duration = Duration::from_secs(5);
#[allow(dead_code)]
const SHUTDOWN_SLOW_WARNING: Duration = Duration::from_secs(20);
const DEFAULT_PROXY_HOST: &str = "127.0.0.1";
const DEFAULT_PAC_SCRIPT: &str = r#"function FindProxyForURL(url, host) {
  return "PROXY 127.0.0.1:%mixed-port%; SOCKS5 127.0.0.1:%mixed-port%; DIRECT;";
}"#;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemProxyConfig {
    pub enable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bypass: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pac_script: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemProxySnapshot {
    pub enabled: bool,
    pub recovering: bool,
    pub mode: Option<String>,
    pub services: Vec<String>,
    pub pac_port: Option<u16>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemProxyActualSnapshot {
    pub services: Vec<SystemProxyServiceSnapshot>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemProxyServiceSnapshot {
    pub service: String,
    pub web_proxy: ProxyEndpoint,
    pub secure_web_proxy: ProxyEndpoint,
    pub socks_proxy: ProxyEndpoint,
    pub auto_proxy: AutoProxyEndpoint,
    pub bypass: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyEndpoint {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoProxyEndpoint {
    pub enabled: bool,
    pub url: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum RollbackStatus {
    NotAttempted,
    Succeeded,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemProxyError {
    pub code: String,
    pub message: String,
    pub rollback_status: RollbackStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actual_snapshot: Option<SystemProxyActualSnapshot>,
    pub uncertain: bool,
}

impl SystemProxyError {
    fn simple(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            rollback_status: RollbackStatus::NotAttempted,
            actual_snapshot: None,
            uncertain: false,
        }
    }
}

impl std::fmt::Display for SystemProxyError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ProxyMode {
    Manual,
    Auto,
}

impl ProxyMode {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Auto => "auto",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ResolvedProxyConfig {
    source: SystemProxyConfig,
    mode: ProxyMode,
    host: String,
    port: u16,
    bypass: Vec<String>,
    pac_script: String,
    services: Vec<String>,
    pac_url: Option<String>,
}

#[derive(Clone, Debug)]
struct AppliedProxyConfig {
    config: ResolvedProxyConfig,
    ownership: Vec<Mutation>,
    committed: bool,
}

#[cfg(target_os = "macos")]
#[derive(Clone, Debug, PartialEq, Eq)]
enum Mutation {
    Manual {
        service: String,
        target: String,
        before: ProxyEndpoint,
        after: ProxyEndpoint,
    },
    Auto {
        service: String,
        before: AutoProxyEndpoint,
        after: AutoProxyEndpoint,
    },
    Bypass {
        service: String,
        before: Vec<String>,
        after: Vec<String>,
    },
}

#[cfg(target_os = "macos")]
#[derive(Debug)]
struct CommandOutput {
    success: bool,
    stdout: String,
    stderr: String,
}

#[cfg(target_os = "macos")]
trait NetworkSetupRunner: Send + Sync {
    fn run(
        &self,
        args: Vec<String>,
    ) -> Pin<Box<dyn Future<Output = Result<CommandOutput, String>> + Send + '_>>;
}

#[cfg(target_os = "macos")]
struct RealNetworkSetupRunner;

#[cfg(target_os = "macos")]
impl NetworkSetupRunner for RealNetworkSetupRunner {
    fn run(
        &self,
        args: Vec<String>,
    ) -> Pin<Box<dyn Future<Output = Result<CommandOutput, String>> + Send + '_>> {
        Box::pin(async move {
            let action = format!("networksetup {}", args.join(" "));
            let mut command = Command::new("/usr/sbin/networksetup");
            command.args(&args).kill_on_drop(true);
            let output = await_networksetup_with_timeout(
                async {
                    command
                        .output()
                        .await
                        .map_err(|error| format!("failed to execute networksetup: {error}"))
                },
                NETWORK_SETUP_TIMEOUT,
                &action,
            )
            .await?;
            Ok(CommandOutput {
                success: output.status.success(),
                stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            })
        })
    }
}

#[cfg(target_os = "macos")]
async fn await_networksetup_with_timeout<T, F>(
    future: F,
    duration: Duration,
    action: &str,
) -> Result<T, String>
where
    F: Future<Output = Result<T, String>>,
{
    timeout(duration, future).await.map_err(|_| {
        format!(
            "{action} timed out after {} seconds",
            duration.as_secs_f64()
        )
    })?
}

#[allow(dead_code)]
async fn await_with_slow_warning<F, W>(future: F, duration: Duration, on_slow: W) -> F::Output
where
    F: Future,
    W: FnOnce(),
{
    tokio::pin!(future);
    tokio::select! {
        result = &mut future => result,
        _ = tokio::time::sleep(duration) => {
            on_slow();
            future.await
        }
    }
}

struct ReconcileTask {
    shutdown: oneshot::Sender<()>,
    task: tauri::async_runtime::JoinHandle<()>,
}

pub struct SystemProxyState {
    #[cfg(target_os = "macos")]
    runner: Arc<dyn NetworkSetupRunner>,
    #[cfg(windows)]
    recovery: std::sync::OnceLock<wininet::Recovery>,
    pac: PacServer,
    transition_lock: Mutex<()>,
    applied: Mutex<Option<AppliedProxyConfig>>,
    reconcile_task: StdMutex<Option<ReconcileTask>>,
    restore_task: StdMutex<Option<JoinHandle<()>>>,
    closing: AtomicBool,
}

impl Default for SystemProxyState {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemProxyState {
    #[cfg(target_os = "macos")]
    pub fn new() -> Self {
        Self::with_runner(Arc::new(RealNetworkSetupRunner))
    }

    #[cfg(windows)]
    pub fn new() -> Self {
        Self::with_runner()
    }

    fn with_runner(#[cfg(target_os = "macos")] runner: Arc<dyn NetworkSetupRunner>) -> Self {
        Self {
            #[cfg(target_os = "macos")]
            runner,
            #[cfg(windows)]
            recovery: std::sync::OnceLock::new(),
            pac: PacServer::new(),
            transition_lock: Mutex::new(()),
            applied: Mutex::new(None),
            reconcile_task: StdMutex::new(None),
            restore_task: StdMutex::new(None),
            closing: AtomicBool::new(false),
        }
    }

    async fn apply_and_persist<F>(
        &self,
        requested: SystemProxyConfig,
        mixed_port: u16,
        persist: F,
    ) -> Result<(SystemProxySnapshot, Value), SystemProxyError>
    where
        F: FnOnce() -> Result<Value, String>,
    {
        let _transition = self.transition_lock.lock().await;
        let previous = self.applied.lock().await.clone();
        if self.is_closing() {
            return Err(SystemProxyError::simple(
                "shuttingDown",
                "application is shutting down",
            ));
        }
        let target = if requested.enable {
            Some(
                self.resolve(requested, mixed_port)
                    .await
                    .map_err(|message| SystemProxyError::simple("invalidConfig", message))?,
            )
        } else {
            None
        };

        let (mut candidate, journal) = self.transition(previous.as_ref(), target).await?;
        match persist() {
            Ok(config) => {
                let keep_pac = candidate
                    .as_ref()
                    .is_some_and(|applied| applied.config.mode == ProxyMode::Auto);
                if let Some(candidate) = candidate.as_mut() {
                    candidate.committed = true;
                }
                *self.applied.lock().await = candidate;
                if !keep_pac {
                    self.pac.stop().await;
                }
                Ok((self.snapshot_locked().await, config))
            }
            Err(error) => {
                let rollback = self.rollback_journal(&journal, None).await;
                let rollback = self
                    .settle_failed_change(previous.as_ref(), candidate.as_ref(), rollback)
                    .await;
                Err(self
                    .transition_error(
                        "configPersistenceFailed",
                        format!(
                            "system proxy changed but configuration persistence failed: {error}"
                        ),
                        rollback,
                    )
                    .await)
            }
        }
    }

    async fn settle_failed_change(
        &self,
        previous: Option<&AppliedProxyConfig>,
        candidate: Option<&AppliedProxyConfig>,
        rollback: Result<(), String>,
    ) -> Result<(), String> {
        let rollback_succeeded = rollback.is_ok();
        let recovery = Self::recovery_state(previous, candidate);
        let pac_owner = if rollback_succeeded {
            previous
        } else {
            previous
                .filter(|applied| applied.config.mode == ProxyMode::Auto)
                .or_else(|| candidate.filter(|applied| applied.config.mode == ProxyMode::Auto))
        };
        let pac_restore = self.restore_pac(pac_owner).await;
        let rollback = rollback.and(pac_restore);
        let applied = if rollback.is_ok() {
            previous.cloned()
        } else {
            recovery
        };
        *self.applied.lock().await = applied;
        rollback
    }
    fn recovery_state(
        previous: Option<&AppliedProxyConfig>,
        candidate: Option<&AppliedProxyConfig>,
    ) -> Option<AppliedProxyConfig> {
        let config = previous
            .filter(|applied| applied.config.mode == ProxyMode::Auto)
            .or_else(|| candidate.filter(|applied| applied.config.mode == ProxyMode::Auto))
            .or(previous)
            .or(candidate)?
            .config
            .clone();
        let ownership = previous
            .into_iter()
            .flat_map(|applied| applied.ownership.iter().cloned())
            .chain(
                candidate
                    .into_iter()
                    .flat_map(|applied| applied.ownership.iter().cloned()),
            )
            .collect();
        Some(AppliedProxyConfig {
            config,
            ownership,
            committed: false,
        })
    }

    async fn resolve(
        &self,
        requested: SystemProxyConfig,
        mixed_port: u16,
    ) -> Result<ResolvedProxyConfig, String> {
        if mixed_port == 0 {
            return Err("system proxy requires a non-zero Mihomo mixed port".into());
        }
        let configured_host = requested
            .host
            .as_deref()
            .unwrap_or(DEFAULT_PROXY_HOST)
            .trim();
        let host = if configured_host.is_empty() {
            DEFAULT_PROXY_HOST.to_string()
        } else {
            configured_host.to_string()
        };
        validate_host(&host)?;
        let mode = match requested.mode.as_deref().unwrap_or("manual") {
            "manual" => ProxyMode::Manual,
            "auto" => ProxyMode::Auto,
            mode => return Err(format!("unsupported system proxy mode: {mode}")),
        };
        let bypass = requested
            .bypass
            .clone()
            .unwrap_or_else(|| {
                #[cfg(windows)]
                return wininet::default_bypass();
                #[cfg(target_os = "macos")]
                Vec::new()
            })
            .into_iter()
            .map(|entry| entry.trim().to_string())
            .filter(|entry| !entry.is_empty())
            .collect::<Vec<_>>();
        if bypass
            .iter()
            .any(|entry| entry.contains('\n') || entry.contains('\0'))
        {
            return Err("system proxy bypass entries must be single-line values".into());
        }
        let pac_script = requested
            .pac_script
            .clone()
            .unwrap_or_else(|| DEFAULT_PAC_SCRIPT.to_string());
        if mode == ProxyMode::Auto && pac_script.trim().is_empty() {
            return Err("PAC script must not be empty".into());
        }
        if mode == ProxyMode::Auto {
            validate_pac_script(&pac_script)?;
        }
        let services = self.list_services().await?;
        if services.is_empty() {
            return Err("macOS reported no enabled network services".into());
        }
        Ok(ResolvedProxyConfig {
            source: requested,
            mode,
            host,
            port: mixed_port,
            bypass,
            pac_script,
            services,
            pac_url: None,
        })
    }

    async fn transition(
        &self,
        previous: Option<&AppliedProxyConfig>,
        mut target: Option<ResolvedProxyConfig>,
    ) -> Result<(Option<AppliedProxyConfig>, Vec<Mutation>), SystemProxyError> {
        let mut journal = Vec::new();
        if let Some(previous) = previous {
            if let Err(message) = self
                .rollback_journal(&previous.ownership, Some(&mut journal))
                .await
            {
                let rollback = if target.is_none() {
                    Err("selective disable cleanup was incomplete".into())
                } else {
                    self.rollback_journal(&journal, None).await
                };
                let rollback = self
                    .settle_failed_change(Some(previous), None, rollback)
                    .await;
                return Err(self
                    .transition_error("transitionFailed", message, rollback)
                    .await);
            }
        }

        let candidate_start = journal.len();
        if let Some(candidate) = target.as_mut() {
            if candidate.mode == ProxyMode::Auto {
                let port = match self
                    .pac
                    .start_or_update(&candidate.pac_script, candidate.port)
                    .await
                {
                    Ok(port) => port,
                    Err(message) => {
                        let rollback = self.rollback_journal(&journal, None).await;
                        let rollback = self.settle_failed_change(previous, None, rollback).await;
                        return Err(self
                            .transition_error("pacServerFailed", message, rollback)
                            .await);
                    }
                };
                candidate.pac_url = Some(format!("http://127.0.0.1:{port}/pac"));
            }
            if let Err(message) = self.apply_resolved(candidate, &mut journal).await {
                let candidate = AppliedProxyConfig {
                    config: candidate.clone(),
                    ownership: journal[candidate_start..].to_vec(),
                    committed: false,
                };
                let rollback = self.rollback_journal(&journal, None).await;
                let rollback = self
                    .settle_failed_change(previous, Some(&candidate), rollback)
                    .await;
                return Err(self
                    .transition_error("networkSetupFailed", message, rollback)
                    .await);
            }
        }

        let applied = target.map(|config| AppliedProxyConfig {
            config,
            ownership: journal[candidate_start..].to_vec(),
            committed: false,
        });
        Ok((applied, journal))
    }

    #[cfg(target_os = "macos")]
    async fn list_services(&self) -> Result<Vec<String>, String> {
        let output = self
            .run_checked(
                vec!["-listallnetworkservices".into()],
                "list network services",
            )
            .await?;
        Ok(parse_network_services(&output.stdout))
    }

    #[cfg(target_os = "macos")]
    async fn apply_resolved(
        &self,
        config: &ResolvedProxyConfig,
        journal: &mut Vec<Mutation>,
    ) -> Result<(), String> {
        match config.mode {
            ProxyMode::Manual => {
                for service in &config.services {
                    // All three networksetup endpoint setters also enable the proxy.
                    for target in ["webproxy", "securewebproxy", "socksfirewallproxy"] {
                        let before = self.read_manual(service, target).await?;
                        let configured = ProxyEndpoint {
                            enabled: true,
                            host: config.host.clone(),
                            port: config.port,
                        };
                        self.write_manual_endpoint(service, target, &configured)
                            .await?;
                        journal.push(Mutation::Manual {
                            service: service.clone(),
                            target: target.into(),
                            before: before.clone(),
                            after: configured.clone(),
                        });
                    }
                    let before = self.read_bypass(service).await?;
                    self.write_bypass(service, &config.bypass).await?;
                    journal.push(Mutation::Bypass {
                        service: service.clone(),
                        before,
                        after: config.bypass.clone(),
                    });
                }
            }
            ProxyMode::Auto => {
                let pac_url = config
                    .pac_url
                    .as_ref()
                    .ok_or_else(|| "PAC URL was not initialized".to_string())?;
                for service in &config.services {
                    let before = self.read_auto(service).await?;
                    let configured = AutoProxyEndpoint {
                        enabled: true,
                        url: pac_url.clone(),
                    };
                    self.write_auto_url(service, pac_url).await?;
                    journal.push(Mutation::Auto {
                        service: service.clone(),
                        before: before.clone(),
                        after: configured.clone(),
                    });
                    self.write_auto_enabled(service, true).await?;
                }
            }
        }
        Ok(())
    }

    async fn rollback_journal(
        &self,
        journal: &[Mutation],
        mut inverse: Option<&mut Vec<Mutation>>,
    ) -> Result<(), String> {
        let mut errors = Vec::new();
        for mutation in journal.iter().rev() {
            match self.rollback_mutation(mutation).await {
                Ok(Some(inverse_mutation)) => {
                    if let Some(inverse) = inverse.as_deref_mut() {
                        inverse.push(inverse_mutation);
                    }
                }
                Ok(None) => {}
                Err(error) => errors.push(error),
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "rollback encountered errors: {}",
                errors.join("; ")
            ))
        }
    }

    #[cfg(target_os = "macos")]
    async fn rollback_mutation(&self, mutation: &Mutation) -> Result<Option<Mutation>, String> {
        match mutation {
            Mutation::Manual {
                service,
                target,
                before,
                after,
            } => {
                let current = self.read_manual(service, target).await?;
                if current != *after {
                    return Ok(None);
                }
                // networksetup enables the proxy when writing an endpoint. An unset
                // endpoint cannot be written as an empty host and port 0.
                let mut restored = before.clone();
                let changed = current.host != before.host || current.port != before.port;
                if changed {
                    if !before.enabled && (before.host.is_empty() || before.port == 0) {
                        restored.host.clone_from(&current.host);
                        restored.port = current.port;
                    } else {
                        self.write_manual_endpoint(service, target, before).await?;
                    }
                }
                if current.enabled != before.enabled || (changed && !before.enabled) {
                    self.write_manual_enabled(service, target, before.enabled)
                        .await?;
                }
                Ok(Some(Mutation::Manual {
                    service: service.clone(),
                    target: target.clone(),
                    before: after.clone(),
                    after: restored,
                }))
            }
            Mutation::Auto {
                service,
                before,
                after,
            } => {
                let current = self.read_auto(service).await?;
                if current != *after {
                    return Ok(None);
                }
                let mut restored = before.clone();
                let changed = current.url != before.url;
                if changed {
                    if !before.enabled && matches!(before.url.as_str(), "" | "(null)") {
                        restored.url.clone_from(&current.url);
                    } else {
                        self.write_auto_url(service, &before.url).await?;
                    }
                }
                if current.enabled != before.enabled || (changed && !before.enabled) {
                    self.write_auto_enabled(service, before.enabled).await?;
                }
                Ok(Some(Mutation::Auto {
                    service: service.clone(),
                    before: after.clone(),
                    after: restored,
                }))
            }
            Mutation::Bypass {
                service,
                before,
                after,
            } => {
                let current = self.read_bypass(service).await?;
                if current != *after {
                    return Ok(None);
                }
                self.write_bypass(service, before).await?;
                Ok(Some(Mutation::Bypass {
                    service: service.clone(),
                    before: after.clone(),
                    after: before.clone(),
                }))
            }
        }
    }

    #[cfg(target_os = "macos")]
    async fn read_manual(&self, service: &str, target: &str) -> Result<ProxyEndpoint, String> {
        let output = self
            .run_checked(
                vec![format!("-get{target}"), service.into()],
                &format!("read {target} for {service}"),
            )
            .await?;
        parse_proxy_endpoint(&output.stdout)
    }

    #[cfg(target_os = "macos")]
    async fn read_auto(&self, service: &str) -> Result<AutoProxyEndpoint, String> {
        let output = self
            .run_checked(
                vec!["-getautoproxyurl".into(), service.into()],
                &format!("read automatic proxy for {service}"),
            )
            .await?;
        parse_auto_proxy_endpoint(&output.stdout)
    }

    #[cfg(target_os = "macos")]
    async fn read_bypass(&self, service: &str) -> Result<Vec<String>, String> {
        let output = self
            .run_checked(
                vec!["-getproxybypassdomains".into(), service.into()],
                &format!("read proxy bypass for {service}"),
            )
            .await?;
        Ok(parse_bypass_domains(&output.stdout))
    }

    #[cfg(target_os = "macos")]
    async fn write_manual_endpoint(
        &self,
        service: &str,
        target: &str,
        value: &ProxyEndpoint,
    ) -> Result<(), String> {
        self.run_checked(
            vec![
                format!("-set{target}"),
                service.into(),
                value.host.clone(),
                value.port.to_string(),
            ],
            &format!("set {target} for {service}"),
        )
        .await?;
        Ok(())
    }

    #[cfg(target_os = "macos")]
    async fn write_manual_enabled(
        &self,
        service: &str,
        target: &str,
        enabled: bool,
    ) -> Result<(), String> {
        self.run_checked(
            vec![
                format!("-set{target}state"),
                service.into(),
                if enabled { "on" } else { "off" }.into(),
            ],
            &format!("set {target} state for {service}"),
        )
        .await?;
        Ok(())
    }

    #[cfg(target_os = "macos")]
    async fn write_auto_url(&self, service: &str, url: &str) -> Result<(), String> {
        self.run_checked(
            vec!["-setautoproxyurl".into(), service.into(), url.into()],
            &format!("set automatic proxy URL for {service}"),
        )
        .await?;
        Ok(())
    }

    #[cfg(target_os = "macos")]
    async fn write_auto_enabled(&self, service: &str, enabled: bool) -> Result<(), String> {
        self.run_checked(
            vec![
                "-setautoproxystate".into(),
                service.into(),
                if enabled { "on" } else { "off" }.into(),
            ],
            &format!("set automatic proxy state for {service}"),
        )
        .await?;
        Ok(())
    }

    #[cfg(target_os = "macos")]
    async fn write_bypass(&self, service: &str, bypass: &[String]) -> Result<(), String> {
        let mut args = vec!["-setproxybypassdomains".into(), service.into()];
        if bypass.is_empty() {
            args.push("Empty".into());
        } else {
            args.extend(bypass.iter().cloned());
        }
        self.run_checked(args, &format!("set proxy bypass for {service}"))
            .await?;
        Ok(())
    }

    async fn restore_pac(&self, previous: Option<&AppliedProxyConfig>) -> Result<(), String> {
        match previous {
            Some(previous) if previous.config.mode == ProxyMode::Auto => self
                .pac
                .start_or_update(&previous.config.pac_script, previous.config.port)
                .await
                .map(|_| ()),
            _ => {
                self.pac.stop().await;
                Ok(())
            }
        }
    }

    async fn transition_error(
        &self,
        code: &str,
        message: String,
        rollback: Result<(), String>,
    ) -> SystemProxyError {
        let (rollback_status, message) = match rollback {
            Ok(()) => (RollbackStatus::Succeeded, message),
            Err(rollback_error) => (
                RollbackStatus::Failed,
                format!("{message}; rollback failed: {rollback_error}"),
            ),
        };
        match self.actual_snapshot().await {
            Ok(actual_snapshot) => SystemProxyError {
                code: code.into(),
                message,
                rollback_status,
                actual_snapshot: Some(actual_snapshot),
                uncertain: false,
            },
            Err(snapshot_error) => SystemProxyError {
                code: code.into(),
                message: format!("{message}; actual state could not be read: {snapshot_error}"),
                rollback_status,
                actual_snapshot: None,
                uncertain: true,
            },
        }
    }

    #[cfg(target_os = "macos")]
    async fn actual_snapshot(&self) -> Result<SystemProxyActualSnapshot, String> {
        let services = self.list_services().await?;
        let mut snapshots = Vec::with_capacity(services.len());
        for service in services {
            snapshots.push(SystemProxyServiceSnapshot {
                web_proxy: self.read_manual(&service, "webproxy").await?,
                secure_web_proxy: self.read_manual(&service, "securewebproxy").await?,
                socks_proxy: self.read_manual(&service, "socksfirewallproxy").await?,
                auto_proxy: self.read_auto(&service).await?,
                bypass: self.read_bypass(&service).await?,
                service,
            });
        }
        Ok(SystemProxyActualSnapshot {
            services: snapshots,
        })
    }

    #[cfg(target_os = "macos")]
    async fn run_checked(&self, args: Vec<String>, action: &str) -> Result<CommandOutput, String> {
        let output = self.runner.run(args).await?;
        if output.success {
            Ok(output)
        } else {
            let detail = output.stderr.trim();
            Err(if detail.is_empty() {
                format!("networksetup failed to {action}")
            } else {
                format!("networksetup failed to {action}: {detail}")
            })
        }
    }

    async fn snapshot_locked(&self) -> SystemProxySnapshot {
        let applied = self.applied.lock().await;
        match applied.as_ref() {
            Some(config) => SystemProxySnapshot {
                enabled: config.committed,
                recovering: !config.committed,
                mode: Some(config.config.mode.as_str().into()),
                services: config.config.services.clone(),
                pac_port: self.pac.port().await,
            },
            None => SystemProxySnapshot {
                enabled: false,
                recovering: false,
                mode: None,
                services: Vec::new(),
                pac_port: None,
            },
        }
    }

    pub async fn snapshot(&self) -> SystemProxySnapshot {
        let _transition = self.transition_lock.lock().await;
        self.snapshot_locked().await
    }

    pub fn start_reconcile_loop(&self, app: AppHandle) {
        let mut current = match self.reconcile_task.lock() {
            Ok(current) => current,
            Err(_) => {
                log::error!("system proxy reconcile task lock was poisoned");
                return;
            }
        };
        if current.is_some() {
            return;
        }
        if self.is_closing() {
            return;
        }
        let (shutdown, mut shutdown_rx) = oneshot::channel();
        let task = tauri::async_runtime::spawn(async move {
            let mut ticker = interval(Duration::from_secs(30));
            ticker.tick().await;
            loop {
                tokio::select! {
                    _ = ticker.tick() => {
                        reconcile_system_proxy(app.clone(), false).await;
                    }
                    _ = &mut shutdown_rx => break,
                }
            }
        });
        *current = Some(ReconcileTask { shutdown, task });
    }

    async fn stop_reconcile_loop(&self) {
        let current = match self.reconcile_task.lock() {
            Ok(mut current) => current.take(),
            Err(_) => {
                log::error!("system proxy reconcile task lock was poisoned");
                None
            }
        };
        if let Some(ReconcileTask { shutdown, task }) = current {
            let _ = shutdown.send(());
            if let Err(error) = task.await {
                log::error!("system proxy reconcile task failed while stopping: {error}");
            }
        }
    }

    pub fn is_closing(&self) -> bool {
        self.closing.load(Ordering::SeqCst)
    }

    pub fn begin_shutdown(&self) {
        self.closing.store(true, Ordering::SeqCst);
    }

    pub fn start_restore_task(&self, app: AppHandle) {
        let mut current = match self.restore_task.lock() {
            Ok(current) => current,
            Err(_) => {
                log::error!("system proxy restore task lock was poisoned");
                return;
            }
        };
        if self.is_closing() || current.as_ref().is_some_and(|task| !task.is_finished()) {
            return;
        }
        *current = Some(tokio::spawn(async move {
            let profiles = app.state::<crate::profiles::ProfileState>();
            let _lock = profiles.lock_mutations().await;
            restore_system_proxy(app.clone()).await;
        }));
    }

    async fn wait_for_restore_task(&self) {
        let task = match self.restore_task.lock() {
            Ok(mut current) => current.take(),
            Err(_) => {
                log::error!("system proxy restore task lock was poisoned");
                None
            }
        };
        if let Some(task) = task {
            if let Err(error) = task.await {
                log::error!("system proxy restore task failed while stopping: {error}");
            }
        }
    }

    pub async fn shutdown_session(&self) -> Result<SystemProxySnapshot, SystemProxyError> {
        self.begin_shutdown();
        self.wait_for_restore_task().await;
        self.stop_reconcile_loop().await;
        self.release_owned().await
    }

    async fn release_owned(&self) -> Result<SystemProxySnapshot, SystemProxyError> {
        let _transition = self.transition_lock.lock().await;
        let previous = self.applied.lock().await.clone();
        let Some(previous) = previous else {
            self.pac.stop().await;
            return Ok(self.snapshot_locked().await);
        };
        let cleanup = self.rollback_journal(&previous.ownership, None).await;
        self.pac.stop().await;
        if cleanup.is_err() {
            if let Some(applied) = self.applied.lock().await.as_mut() {
                applied.committed = false;
            }
        }
        match cleanup {
            Err(message) => Err(self
                .transition_error(
                    "shutdownFailed",
                    message,
                    Err("session cleanup was incomplete".into()),
                )
                .await),
            Ok(()) => {
                *self.applied.lock().await = None;
                Ok(self.snapshot_locked().await)
            }
        }
    }

    pub async fn reconcile(&self, resume: bool) -> Result<SystemProxySnapshot, SystemProxyError> {
        let _transition = self.transition_lock.lock().await;
        if self.is_closing() {
            return Err(SystemProxyError::simple(
                "shuttingDown",
                "application is shutting down",
            ));
        }
        let Some(mut applied) = self.applied.lock().await.clone() else {
            return Ok(self.snapshot_locked().await);
        };
        if !applied.committed {
            return Ok(self.snapshot_locked().await);
        }
        let services = self
            .list_services()
            .await
            .map_err(|message| SystemProxyError::simple("reconcileFailed", message))?;
        let new_services = services
            .iter()
            .filter(|service| !applied.config.services.contains(service))
            .cloned()
            .collect::<Vec<_>>();
        let mut journal = Vec::new();

        if resume {
            if let Err(message) = self
                .reapply_reverted_ownership(&applied.ownership, &mut journal)
                .await
            {
                let rollback = self.rollback_journal(&journal, None).await;
                return Err(self
                    .transition_error("resumeReconcileFailed", message, rollback)
                    .await);
            }
        }

        if !new_services.is_empty() {
            let mut config = applied.config.clone();
            config.services = new_services.clone();
            if let Err(message) = self.apply_resolved(&config, &mut journal).await {
                let rollback = self.rollback_journal(&journal, None).await;
                return Err(self
                    .transition_error("serviceReconcileFailed", message, rollback)
                    .await);
            }
            applied.config.services.extend(new_services);
        }

        applied.ownership.extend(journal);
        *self.applied.lock().await = Some(applied);
        Ok(self.snapshot_locked().await)
    }

    #[cfg(target_os = "macos")]
    async fn reapply_reverted_ownership(
        &self,
        ownership: &[Mutation],
        journal: &mut Vec<Mutation>,
    ) -> Result<(), String> {
        for mutation in ownership {
            match mutation {
                Mutation::Manual {
                    service,
                    target,
                    before,
                    after,
                } => {
                    let current = self.read_manual(service, target).await?;
                    if current != *before {
                        continue;
                    }
                    if current.host != after.host || current.port != after.port {
                        self.write_manual_endpoint(service, target, after).await?;
                    }
                    if current.enabled != after.enabled {
                        self.write_manual_enabled(service, target, after.enabled)
                            .await?;
                    }
                    journal.push(mutation.clone());
                }
                Mutation::Auto {
                    service,
                    before,
                    after,
                } => {
                    let current = self.read_auto(service).await?;
                    if current != *before {
                        continue;
                    }
                    if current.url != after.url {
                        self.write_auto_url(service, &after.url).await?;
                    }
                    if current.enabled != after.enabled {
                        self.write_auto_enabled(service, after.enabled).await?;
                    }
                    journal.push(mutation.clone());
                }
                Mutation::Bypass {
                    service,
                    before,
                    after,
                } => {
                    let current = self.read_bypass(service).await?;
                    if current != *before {
                        continue;
                    }
                    self.write_bypass(service, after).await?;
                    journal.push(mutation.clone());
                }
            }
        }
        Ok(())
    }
}

fn validate_host(host: &str) -> Result<(), String> {
    if host.is_empty() {
        return Err("system proxy host must not be empty".into());
    }
    if host.chars().any(char::is_whitespace) || host.contains('\0') {
        return Err("system proxy host must not contain whitespace".into());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn parse_network_services(output: &str) -> Vec<String> {
    output
        .lines()
        .skip(1)
        .map(str::trim)
        .filter(|service| !service.is_empty() && !service.starts_with('*'))
        .map(str::to_string)
        .collect()
}

#[cfg(target_os = "macos")]
fn parse_proxy_endpoint(output: &str) -> Result<ProxyEndpoint, String> {
    Ok(ProxyEndpoint {
        enabled: parse_enabled(output)?,
        host: parse_field(output, "Server:").unwrap_or_default().into(),
        port: parse_field(output, "Port:")
            .unwrap_or("0")
            .parse()
            .map_err(|error| format!("invalid proxy port returned by macOS: {error}"))?,
    })
}

#[cfg(target_os = "macos")]
fn parse_auto_proxy_endpoint(output: &str) -> Result<AutoProxyEndpoint, String> {
    Ok(AutoProxyEndpoint {
        enabled: parse_enabled(output)?,
        url: parse_field(output, "URL:").unwrap_or_default().into(),
    })
}

#[cfg(target_os = "macos")]
fn parse_enabled(output: &str) -> Result<bool, String> {
    match parse_field(output, "Enabled:") {
        Some("Yes") => Ok(true),
        Some("No") => Ok(false),
        value => Err(format!(
            "invalid proxy enabled state returned by macOS: {}",
            value.unwrap_or("missing")
        )),
    }
}

#[cfg(target_os = "macos")]
fn parse_bypass_domains(output: &str) -> Vec<String> {
    output
        .lines()
        .map(str::trim)
        .filter(|line| {
            let lowercase = line.to_ascii_lowercase();
            !line.is_empty()
                && !line.eq_ignore_ascii_case("Bypass Domains:")
                && !lowercase.starts_with("there aren't any bypass domains set on")
        })
        .map(str::to_string)
        .collect()
}

#[cfg(target_os = "macos")]
fn parse_field<'a>(output: &'a str, key: &str) -> Option<&'a str> {
    output
        .lines()
        .find_map(|line| line.trim().strip_prefix(key).map(str::trim))
}

fn mixed_port(config: &ConfigState) -> Result<u16, String> {
    let value = config
        .controlled_mihomo_config()?
        .get("mixed-port")
        .and_then(Value::as_u64)
        .ok_or_else(|| "controlled Mihomo configuration has no numeric mixed-port".to_string())?;
    u16::try_from(value).map_err(|_| "Mihomo mixed-port is outside the valid range".to_string())
}

fn stored_proxy_config(config: &ConfigState) -> Result<SystemProxyConfig, String> {
    let app = config.app_config()?;
    stored_proxy_config_from_value(&app)
}

fn stored_proxy_config_from_value(app: &Value) -> Result<SystemProxyConfig, String> {
    serde_json::from_value(app.get("sysProxy").cloned().unwrap_or_else(|| {
        json!({
            "enable": false,
            "mode": "manual"
        })
    }))
    .map_err(|error| format!("invalid stored system proxy configuration: {error}"))
}

async fn apply_requested(
    app: &AppHandle,
    proxy: &SystemProxyState,
    config: &ConfigState,
    requested: SystemProxyConfig,
) -> Result<SystemProxySnapshot, SystemProxyError> {
    let port = if requested.enable {
        if !app
            .state::<crate::core::CoreState>()
            .is_running()
            .await
            .unwrap_or(false)
        {
            let error = SystemProxyError::simple(
                "coreNotRunning",
                "start the core before enabling the system proxy",
            );
            return Err(emit_proxy_error(app, proxy, error).await);
        }
        match mixed_port(config) {
            Ok(port) => port,
            Err(message) => {
                let error = SystemProxyError::simple("invalidMixedPort", message);
                return Err(emit_proxy_error(app, proxy, error).await);
            }
        }
    } else {
        // A disabled transition never resolves a new proxy target.
        1
    };
    #[cfg(windows)]
    if requested.enable {
        let core = app.state::<crate::core::CoreState>();
        if let Err(message) = core
            .check_mixed_port(port)
            .await
            .and_then(|_| proxy.ensure_watcher())
        {
            let error = SystemProxyError::simple("proxyUnavailable", message);
            return Err(emit_proxy_error(app, proxy, error).await);
        }
    }
    let persisted_request = requested.clone();
    let result = proxy
        .apply_and_persist(requested, port, || {
            config.patch_app_config_value(json!({ "sysProxy": persisted_request }))
        })
        .await;
    let (snapshot, app_config) = match result {
        Ok(result) => result,
        Err(error) => {
            return Err(emit_proxy_error(app, proxy, error).await);
        }
    };
    if let Err(error) = app.emit("config://app-changed", app_config) {
        log::warn!("failed to emit app configuration change: {error}");
    }
    if let Err(error) = app.emit("system-proxy://state-changed", snapshot.clone()) {
        log::warn!("failed to emit system proxy state change: {error}");
    }
    Ok(snapshot)
}

#[tauri::command]
pub async fn apply_system_proxy(
    app: AppHandle,
    proxy: State<'_, SystemProxyState>,
    config: State<'_, ConfigState>,
    settings: SystemProxyConfig,
) -> Result<SystemProxySnapshot, SystemProxyError> {
    let profiles = app.state::<crate::profiles::ProfileState>();
    let _lock = profiles.lock_mutations().await;
    #[cfg(windows)]
    let settings = wininet::validate_settings(settings)
        .map_err(|e| SystemProxyError::simple("invalidConfig", e))?;
    apply_requested(&app, &proxy, &config, settings).await
}

#[tauri::command]
pub async fn save_system_proxy_settings(
    app: AppHandle,
    proxy: State<'_, SystemProxyState>,
    config: State<'_, ConfigState>,
    mut settings: SystemProxyConfig,
) -> Result<SystemProxySnapshot, SystemProxyError> {
    let profiles = app.state::<crate::profiles::ProfileState>();
    let _guard = profiles.lock_mutations().await;
    // Saving the PAC or bypass list must not enable a disabled proxy.
    settings.enable = proxy.snapshot().await.enabled;
    #[cfg(windows)]
    let settings = wininet::validate_settings(settings)
        .map_err(|e| SystemProxyError::simple("invalidConfig", e))?;
    apply_requested(&app, &proxy, &config, settings).await
}

#[tauri::command]
pub async fn trigger_system_proxy(
    app: AppHandle,
    proxy: State<'_, SystemProxyState>,
    config: State<'_, ConfigState>,
    enable: bool,
) -> Result<SystemProxySnapshot, SystemProxyError> {
    let profiles = app.state::<crate::profiles::ProfileState>();
    let _lock = profiles.lock_mutations().await;
    let mut settings = match stored_proxy_config(&config) {
        Ok(settings) => settings,
        Err(message) => {
            let error = SystemProxyError::simple("invalidStoredConfig", message);
            return Err(emit_proxy_error(&app, &proxy, error).await);
        }
    };
    settings.enable = enable;
    apply_requested(&app, &proxy, &config, settings).await
}

// The caller holds the profile lifecycle lock, also used by proxy activation.
pub(crate) async fn disable_system_proxy_before_stop(app: &AppHandle) -> Result<(), String> {
    let config = app.state::<ConfigState>();
    let proxy = app.state::<SystemProxyState>();
    let mut settings = stored_proxy_config(&config)?;
    settings.enable = false;
    apply_requested(app, &proxy, &config, settings)
        .await
        .map(|_| ())
        .map_err(|error| error.message)
}

#[tauri::command]
pub async fn get_system_proxy_state(
    proxy: State<'_, SystemProxyState>,
) -> Result<SystemProxySnapshot, String> {
    Ok(proxy.snapshot().await)
}

#[tauri::command]
pub async fn get_pac_port(proxy: State<'_, SystemProxyState>) -> Result<u16, String> {
    Ok(proxy.snapshot().await.pac_port.unwrap_or(0))
}

async fn emit_proxy_error(
    app: &AppHandle,
    proxy: &SystemProxyState,
    mut error: SystemProxyError,
) -> SystemProxyError {
    if error.code != "shuttingDown" && error.actual_snapshot.is_none() {
        match proxy.actual_snapshot().await {
            Ok(snapshot) => error.actual_snapshot = Some(snapshot),
            Err(snapshot_error) => {
                error.uncertain = true;
                error.message = format!(
                    "{}; actual state could not be read: {snapshot_error}",
                    error.message
                );
            }
        }
    }
    if let Err(emit_error) = app.emit("system-proxy://error", error.clone()) {
        log::warn!("failed to emit system proxy error: {emit_error}");
    }
    if let Err(emit_error) = app.emit("system-proxy://state-changed", proxy.snapshot().await) {
        log::warn!("failed to emit system proxy state after error: {emit_error}");
    }
    error
}

pub async fn reconcile_system_proxy(app: AppHandle, resume: bool) {
    let proxy = app.state::<SystemProxyState>();
    match proxy.reconcile(resume).await {
        Ok(snapshot) => {
            let _ = app.emit("system-proxy://state-changed", snapshot);
        }
        Err(error) => {
            let error = emit_proxy_error(&app, &proxy, error).await;
            log::error!("system proxy reconcile failed: {error}");
        }
    }
}

#[allow(dead_code)]
pub async fn shutdown_system_proxy(app: AppHandle) {
    let proxy = app.state::<SystemProxyState>();
    let result = await_with_slow_warning(proxy.shutdown_session(), SHUTDOWN_SLOW_WARNING, || {
        log::warn!(
            "system proxy shutdown cleanup is still running after {} seconds",
            SHUTDOWN_SLOW_WARNING.as_secs()
        );
    })
    .await;
    match result {
        Ok(snapshot) => {
            let _ = app.emit("system-proxy://state-changed", snapshot);
        }
        Err(error) => {
            let _ = app.emit("system-proxy://error", error.clone());
            let _ = app.emit("system-proxy://state-changed", proxy.snapshot().await);
            log::error!("system proxy shutdown cleanup failed: {error}");
        }
    }
}

// A dead listener must never be reinstated by a configuration write rollback.
// Keep the user's intent on disk, but relinquish only this session's changes.
pub(crate) async fn release_after_core_exit(app: &AppHandle) -> Result<(), SystemProxyError> {
    let proxy = app.state::<SystemProxyState>();
    let snapshot = proxy.snapshot().await;
    if !snapshot.enabled && !snapshot.recovering {
        return Ok(());
    }
    match proxy.release_owned().await {
        Ok(snapshot) => {
            let _ = app.emit("system-proxy://state-changed", snapshot);
            Ok(())
        }
        Err(error) => Err(emit_proxy_error(app, &proxy, error).await),
    }
}

fn startup_reset_allowed(closing: bool, code: &str) -> bool {
    !closing && code != "coreNotRunning"
}

#[test]
fn never_clear_proxy_intent_while_waiting_for_the_core() {
    assert!(!startup_reset_allowed(false, "coreNotRunning"));
    assert!(!startup_reset_allowed(true, "invalidMixedPort"));
    assert!(startup_reset_allowed(false, "invalidMixedPort"));
}

// Called under the profile lifecycle lock, after the core health check.
pub async fn restore_system_proxy(app: AppHandle) {
    let config = app.state::<ConfigState>();
    let proxy = app.state::<SystemProxyState>();
    if proxy.is_closing()
        || proxy.snapshot().await.enabled
        || !app
            .state::<crate::core::CoreState>()
            .is_running()
            .await
            .unwrap_or(false)
    {
        return;
    }
    let (app_config, startup_revision) = match config.app_config_with_revision() {
        Ok(snapshot) => snapshot,
        Err(error) => {
            let error = emit_proxy_error(
                &app,
                &proxy,
                SystemProxyError::simple("invalidStoredConfig", error),
            )
            .await;
            log::error!("system proxy startup config read error: {error}");
            return;
        }
    };
    let settings = match stored_proxy_config_from_value(&app_config) {
        Ok(settings) if settings.enable => settings,
        Ok(_) => return,
        Err(error) => {
            log::error!("failed to read system proxy startup state: {error}");
            let error = emit_proxy_error(
                &app,
                &proxy,
                SystemProxyError::simple("invalidStoredConfig", error),
            )
            .await;
            log::error!("system proxy startup config error: {error}");
            clear_startup_proxy_state(&app, &config, &proxy, startup_revision).await;
            return;
        }
    };
    if let Err(error) = apply_requested(&app, &proxy, &config, settings).await {
        log::error!("failed to restore system proxy at startup: {error}");
        if startup_reset_allowed(proxy.is_closing(), &error.code) {
            clear_startup_proxy_state(&app, &config, &proxy, startup_revision).await;
        }
    }
}

async fn clear_startup_proxy_state(
    app: &AppHandle,
    config: &ConfigState,
    proxy: &SystemProxyState,
    startup_revision: u64,
) {
    let clear_result = {
        let _transition = proxy.transition_lock.lock().await;
        if proxy.is_closing() {
            return;
        }
        config.patch_app_config_if_revision(
            json!({ "sysProxy": { "enable": false } }),
            startup_revision,
        )
    };
    let app_config = match clear_result {
        Ok(Some(app_config)) => app_config,
        Ok(None) => {
            log::info!("skipped stale system proxy startup reset after newer config write");
            return;
        }
        Err(config_error) => {
            log::error!("failed to clear stale system proxy startup state: {config_error}");
            let error = emit_proxy_error(
                app,
                proxy,
                SystemProxyError::simple("startupConfigResetFailed", config_error),
            )
            .await;
            log::error!("system proxy startup config reset error: {error}");
            json!({ "sysProxy": { "enable": false } })
        }
    };
    let _ = app.emit("config://app-changed", app_config);
    let _ = app.emit("system-proxy://state-changed", proxy.snapshot().await);
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use std::collections::{HashMap, HashSet, VecDeque};

    #[derive(Clone, Debug, Default)]
    struct FakeProxy {
        enabled: bool,
        host: String,
        port: u16,
    }

    #[derive(Clone, Debug, Default)]
    struct FakeAutoProxy {
        enabled: bool,
        url: String,
    }

    #[derive(Default)]
    struct FakeState {
        commands: Vec<Vec<String>>,
        services: Vec<String>,
        failed_services: HashSet<String>,
        manual: HashMap<(String, String), FakeProxy>,
        auto: HashMap<String, FakeAutoProxy>,
        bypass: HashMap<String, Vec<String>>,
        fail_actions: VecDeque<String>,
    }

    #[derive(Default)]
    struct FakeRunner {
        state: std::sync::Mutex<FakeState>,
    }

    impl FakeRunner {
        fn with_services(services: &[&str]) -> Arc<Self> {
            Arc::new(Self {
                state: std::sync::Mutex::new(FakeState {
                    services: services.iter().map(|service| service.to_string()).collect(),
                    ..Default::default()
                }),
            })
        }

        fn fail_once(&self, action: &str) {
            let mut state = self.state.lock().unwrap();
            state.fail_actions.clear();
            state.fail_actions.push_back(action.into());
        }

        fn fail_sequence(&self, actions: &[&str]) {
            let mut state = self.state.lock().unwrap();
            state.fail_actions = actions.iter().map(|action| (*action).to_string()).collect();
        }

        fn fail_service(&self, service: &str) {
            self.state
                .lock()
                .unwrap()
                .failed_services
                .insert(service.into());
        }

        fn commands(&self) -> Vec<Vec<String>> {
            self.state.lock().unwrap().commands.clone()
        }
    }

    #[cfg(target_os = "macos")]
    impl NetworkSetupRunner for FakeRunner {
        fn run(
            &self,
            args: Vec<String>,
        ) -> Pin<Box<dyn Future<Output = Result<CommandOutput, String>> + Send + '_>> {
            Box::pin(async move {
                let mut state = self.state.lock().unwrap();
                state.commands.push(args.clone());
                if state
                    .fail_actions
                    .front()
                    .is_some_and(|action| args.first() == Some(action))
                {
                    state.fail_actions.pop_front();
                    return Ok(CommandOutput {
                        success: false,
                        stdout: String::new(),
                        stderr: "injected failure".into(),
                    });
                }
                let action = args.first().map(String::as_str).unwrap_or_default();
                if args
                    .get(1)
                    .is_some_and(|service| state.failed_services.contains(service))
                {
                    return Ok(CommandOutput {
                        success: false,
                        stdout: String::new(),
                        stderr: "injected persistent service failure".into(),
                    });
                }
                let stdout = match action {
                    "-listallnetworkservices" => format!(
                        "An asterisk (*) denotes that a network service is disabled.\n{}\n* Disabled\n",
                        state.services.join("\n")
                    ),
                    action if action.starts_with("-set") && action.ends_with("state") => {
                        let target = action
                            .trim_start_matches("-set")
                            .trim_end_matches("state");
                        let service = args[1].clone();
                        let enabled = args[2] == "on";
                        if target == "autoproxy" {
                            state.auto.entry(service).or_default().enabled = enabled;
                        } else {
                            state
                                .manual
                                .entry((service, target.into()))
                                .or_default()
                                .enabled = enabled;
                        }
                        String::new()
                    }
                    "-setwebproxy" | "-setsecurewebproxy" | "-setsocksfirewallproxy" => {
                        let target = action.trim_start_matches("-set").to_string();
                        let proxy = state
                            .manual
                            .entry((args[1].clone(), target))
                            .or_default();
                        proxy.enabled = true;
                        proxy.host = args[2].clone();
                        proxy.port = args[3].parse().unwrap();
                        String::new()
                    }
                    "-getwebproxy" | "-getsecurewebproxy" | "-getsocksfirewallproxy" => {
                        let target = action.trim_start_matches("-get").to_string();
                        let proxy = state
                            .manual
                            .get(&(args[1].clone(), target))
                            .cloned()
                            .unwrap_or_default();
                        format!(
                            "Enabled: {}\nServer: {}\nPort: {}\nAuthenticated Proxy Enabled: 0\n",
                            if proxy.enabled { "Yes" } else { "No" },
                            proxy.host,
                            proxy.port
                        )
                    }
                    "-setproxybypassdomains" => {
                        state.bypass.insert(
                            args[1].clone(),
                            if args[2..] == ["Empty"] {
                                Vec::new()
                            } else {
                                args[2..].to_vec()
                            },
                        );
                        String::new()
                    }
                    "-getproxybypassdomains" => state
                        .bypass
                        .get(&args[1])
                        .map(|domains| domains.join("\n"))
                        .unwrap_or_else(|| {
                            format!("There aren't any bypass domains set on {}.\n", args[1])
                        }),
                    "-setautoproxyurl" => {
                        let auto = state.auto.entry(args[1].clone()).or_default();
                        auto.enabled = true;
                        auto.url = args[2].clone();
                        String::new()
                    }
                    "-getautoproxyurl" => {
                        let proxy = state.auto.get(&args[1]).cloned().unwrap_or_default();
                        format!(
                            "URL: {}\nEnabled: {}\n",
                            proxy.url,
                            if proxy.enabled { "Yes" } else { "No" }
                        )
                    }
                    _ => panic!("unexpected fake networksetup arguments: {args:?}"),
                };
                Ok(CommandOutput {
                    success: true,
                    stdout,
                    stderr: String::new(),
                })
            })
        }
    }

    #[tokio::test]
    async fn networksetup_timeout_helper_reports_action_without_running_command() {
        let error = await_networksetup_with_timeout(
            std::future::pending::<Result<(), String>>(),
            Duration::from_millis(1),
            "test network service",
        )
        .await
        .unwrap_err();

        assert!(error.contains("timed out"));
        assert!(error.contains("test network service"));
    }

    #[tokio::test]
    async fn slow_warning_keeps_awaiting_the_same_future() {
        let creations = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let executions = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let warnings = Arc::new(std::sync::atomic::AtomicUsize::new(0));

        let future = {
            let creations = Arc::clone(&creations);
            let executions = Arc::clone(&executions);
            move || {
                creations.fetch_add(1, Ordering::SeqCst);
                async move {
                    executions.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    "cleanup complete"
                }
            }
        }();
        let warnings_for_callback = Arc::clone(&warnings);

        let result = await_with_slow_warning(future, Duration::from_millis(1), move || {
            warnings_for_callback.fetch_add(1, Ordering::SeqCst);
        })
        .await;

        assert_eq!(result, "cleanup complete");
        assert_eq!(creations.load(Ordering::SeqCst), 1);
        assert_eq!(executions.load(Ordering::SeqCst), 1);
        assert_eq!(warnings.load(Ordering::SeqCst), 1);
    }

    fn settings(mode: &str) -> SystemProxyConfig {
        SystemProxyConfig {
            enable: true,
            host: Some("127.0.0.1".into()),
            mode: Some(mode.into()),
            bypass: Some(vec!["localhost".into(), "*.local".into()]),
            pac_script: Some(
                "function FindProxyForURL(url, host) { return 'PROXY 127.0.0.1:%mixed-port%'; }"
                    .into(),
            ),
        }
    }

    #[test]
    fn parses_only_enabled_network_services() {
        assert_eq!(
            parse_network_services(
                "An asterisk (*) denotes disabled services.\nWi-Fi\n* Thunderbolt Bridge\nUSB LAN\n"
            ),
            vec!["Wi-Fi", "USB LAN"]
        );
    }

    #[test]
    fn parses_real_macos_empty_bypass_fixture() {
        assert_eq!(
            parse_bypass_domains("There aren't any bypass domains set on Wi-Fi.\n"),
            Vec::<String>::new()
        );
        assert_eq!(
            parse_bypass_domains("Bypass Domains:\n"),
            Vec::<String>::new()
        );
    }
    #[tokio::test]
    async fn crash_cleanup_releases_manual_and_pac_without_closing_the_session() {
        let runner = FakeRunner::with_services(&["Wi-Fi"]);
        let proxy = SystemProxyState::with_runner(runner.clone());
        for mode in ["manual", "auto", "manual"] {
            let (active, _) = proxy
                .apply_and_persist(settings(mode), 7890, || Ok(json!({})))
                .await
                .unwrap();
            assert!(active.enabled);
            let released = proxy.release_owned().await.unwrap();
            assert!(!released.enabled && !released.recovering && released.pac_port.is_none());
            assert!(!proxy.is_closing());
            let state = runner.state.lock().unwrap();
            assert!(state.manual.values().all(|entry| !entry.enabled));
            assert!(state.auto.values().all(|entry| !entry.enabled));
        }
    }

    #[tokio::test]
    async fn manual_mode_sets_http_https_socks_and_bypass_on_every_service() {
        let runner = FakeRunner::with_services(&["Wi-Fi", "USB LAN"]);
        let proxy = SystemProxyState::with_runner(runner.clone());
        let result = proxy
            .apply_and_persist(settings("manual"), 7890, || Ok(json!({})))
            .await
            .unwrap();

        assert!(result.0.enabled);
        assert_eq!(result.0.services, vec!["Wi-Fi", "USB LAN"]);
        assert!(!result.0.recovering);
        let state = runner.state.lock().unwrap();
        for service in ["Wi-Fi", "USB LAN"] {
            for target in ["webproxy", "securewebproxy", "socksfirewallproxy"] {
                let value = &state.manual[&(service.into(), target.into())];
                assert!(value.enabled);
                assert_eq!(value.host, "127.0.0.1");
                assert_eq!(value.port, 7890);
            }
            assert_eq!(state.bypass[service], vec!["localhost", "*.local"]);
        }
    }

    #[tokio::test]
    async fn auto_mode_serves_configured_pac_and_enables_every_service() {
        let runner = FakeRunner::with_services(&["Wi-Fi", "Ethernet"]);
        let proxy = SystemProxyState::with_runner(runner.clone());
        let (snapshot, _) = proxy
            .apply_and_persist(settings("auto"), 7890, || Ok(json!({})))
            .await
            .unwrap();
        let pac_port = snapshot.pac_port.unwrap();
        let body = reqwest::get(format!("http://127.0.0.1:{pac_port}/pac"))
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(body.contains("127.0.0.1:7890"));
        {
            let state = runner.state.lock().unwrap();
            assert!(state.auto.values().all(|proxy| proxy.enabled));
            assert!(state
                .auto
                .values()
                .all(|proxy| proxy.url == format!("http://127.0.0.1:{pac_port}/pac")));
        }
        proxy.pac.stop().await;
    }

    #[tokio::test]
    async fn disable_only_turns_off_values_that_still_match_this_session() {
        let runner = FakeRunner::with_services(&["Wi-Fi"]);
        let proxy = SystemProxyState::with_runner(runner.clone());
        proxy
            .apply_and_persist(settings("manual"), 7890, || Ok(json!({})))
            .await
            .unwrap();
        runner
            .state
            .lock()
            .unwrap()
            .manual
            .get_mut(&("Wi-Fi".into(), "webproxy".into()))
            .unwrap()
            .host = "external.proxy".into();

        let mut disabled = settings("manual");
        disabled.enable = false;
        proxy
            .apply_and_persist(disabled, 7890, || Ok(json!({})))
            .await
            .unwrap();
        let state = runner.state.lock().unwrap();
        assert!(state.manual[&("Wi-Fi".into(), "webproxy".into())].enabled);
        assert!(!state.manual[&("Wi-Fi".into(), "securewebproxy".into())].enabled);
        assert!(!state.manual[&("Wi-Fi".into(), "socksfirewallproxy".into())].enabled);
    }

    #[tokio::test]
    async fn disable_restores_captured_bypass_when_it_is_still_owned() {
        let runner = FakeRunner::with_services(&["Wi-Fi"]);
        runner
            .state
            .lock()
            .unwrap()
            .bypass
            .insert("Wi-Fi".into(), vec!["corp.example".into()]);
        let proxy = SystemProxyState::with_runner(runner.clone());
        proxy
            .apply_and_persist(settings("manual"), 7890, || Ok(json!({})))
            .await
            .unwrap();

        let mut disabled = settings("manual");
        disabled.enable = false;
        proxy
            .apply_and_persist(disabled, 7890, || Ok(json!({})))
            .await
            .unwrap();

        assert_eq!(
            runner.state.lock().unwrap().bypass["Wi-Fi"],
            vec!["corp.example"]
        );
    }

    #[tokio::test]
    async fn disable_preserves_bypass_changed_by_an_external_owner() {
        let runner = FakeRunner::with_services(&["Wi-Fi"]);
        let proxy = SystemProxyState::with_runner(runner.clone());
        proxy
            .apply_and_persist(settings("manual"), 7890, || Ok(json!({})))
            .await
            .unwrap();
        runner
            .state
            .lock()
            .unwrap()
            .bypass
            .insert("Wi-Fi".into(), vec!["external.example".into()]);

        let mut disabled = settings("manual");
        disabled.enable = false;
        proxy
            .apply_and_persist(disabled, 7890, || Ok(json!({})))
            .await
            .unwrap();

        assert_eq!(
            runner.state.lock().unwrap().bypass["Wi-Fi"],
            vec!["external.example"]
        );
    }

    #[tokio::test]
    async fn malformed_auto_is_rejected_before_mutating_existing_manual_proxy() {
        let runner = FakeRunner::with_services(&["Wi-Fi"]);
        let proxy = SystemProxyState::with_runner(runner.clone());
        proxy
            .apply_and_persist(settings("manual"), 7890, || Ok(json!({})))
            .await
            .unwrap();
        let set_count = runner
            .commands()
            .iter()
            .filter(|args| {
                args.first()
                    .is_some_and(|action| action.starts_with("-set"))
            })
            .count();
        let mut malformed = settings("auto");
        malformed.pac_script = Some("not a PAC script".into());

        let error = proxy
            .apply_and_persist(malformed, 7890, || Ok(json!({})))
            .await
            .unwrap_err();

        assert_eq!(error.code, "invalidConfig");
        assert_eq!(proxy.snapshot().await.mode.as_deref(), Some("manual"));
        assert_eq!(
            runner
                .commands()
                .iter()
                .filter(|args| args
                    .first()
                    .is_some_and(|action| action.starts_with("-set")))
                .count(),
            set_count
        );
    }

    #[tokio::test]
    async fn failed_transition_restores_previous_mode_and_does_not_persist() {
        let runner = FakeRunner::with_services(&["Wi-Fi"]);
        let proxy = SystemProxyState::with_runner(runner.clone());
        proxy
            .apply_and_persist(settings("manual"), 7890, || Ok(json!({})))
            .await
            .unwrap();
        runner.fail_once("-setautoproxystate");
        let persisted = std::sync::atomic::AtomicBool::new(false);
        let error = proxy
            .apply_and_persist(settings("auto"), 7890, || {
                persisted.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(json!({}))
            })
            .await
            .unwrap_err();
        assert_eq!(error.rollback_status, RollbackStatus::Succeeded);
        assert!(!persisted.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(proxy.snapshot().await.mode.as_deref(), Some("manual"));
        {
            let state = runner.state.lock().unwrap();
            assert!(state.manual.values().all(|proxy| proxy.enabled));
        }
        proxy.pac.stop().await;
    }

    #[tokio::test]
    async fn persistence_failure_rolls_operating_system_back() {
        let runner = FakeRunner::with_services(&["Wi-Fi"]);
        let proxy = SystemProxyState::with_runner(runner.clone());
        let error = proxy
            .apply_and_persist(settings("manual"), 7890, || {
                Err("injected config write failure".into())
            })
            .await
            .unwrap_err();
        assert_eq!(error.code, "configPersistenceFailed");
        assert_eq!(error.rollback_status, RollbackStatus::Succeeded);
        assert!(!proxy.snapshot().await.enabled);
        assert!(runner
            .state
            .lock()
            .unwrap()
            .manual
            .values()
            .all(|proxy| !proxy.enabled));
    }

    #[tokio::test]
    async fn persistence_rollback_preserves_external_changes() {
        let runner = FakeRunner::with_services(&["Wi-Fi"]);
        let proxy = SystemProxyState::with_runner(runner.clone());
        let external_runner = runner.clone();
        let error = proxy
            .apply_and_persist(settings("manual"), 7890, move || {
                let mut state = external_runner.state.lock().unwrap();
                state
                    .manual
                    .get_mut(&("Wi-Fi".into(), "webproxy".into()))
                    .unwrap()
                    .host = "external.proxy".into();
                state
                    .bypass
                    .insert("Wi-Fi".into(), vec!["external.example".into()]);
                Err("injected config write failure".into())
            })
            .await
            .unwrap_err();

        assert_eq!(error.rollback_status, RollbackStatus::Succeeded);
        let state = runner.state.lock().unwrap();
        assert_eq!(
            state.manual[&("Wi-Fi".into(), "webproxy".into())].host,
            "external.proxy"
        );
        assert_eq!(state.bypass["Wi-Fi"], vec!["external.example"]);
    }

    #[tokio::test]
    async fn rollback_failure_reports_actual_state_or_uncertainty() {
        let runner = FakeRunner::with_services(&["Wi-Fi"]);
        let proxy = SystemProxyState::with_runner(runner.clone());
        let failing_runner = runner.clone();
        let error = proxy
            .apply_and_persist(settings("manual"), 7890, move || {
                failing_runner.fail_once("-getproxybypassdomains");
                Err("injected config write failure".into())
            })
            .await
            .unwrap_err();

        assert_eq!(error.rollback_status, RollbackStatus::Failed);
        assert!(error.actual_snapshot.is_some() || error.uncertain);
    }

    #[tokio::test]
    async fn failed_initial_manual_persistence_retains_ownership_for_shutdown() {
        let runner = FakeRunner::with_services(&["Wi-Fi"]);
        let proxy = SystemProxyState::with_runner(runner.clone());
        let failing_runner = runner.clone();

        let error = proxy
            .apply_and_persist(settings("manual"), 7890, move || {
                failing_runner.fail_once("-getproxybypassdomains");
                Err("injected config write failure".into())
            })
            .await
            .unwrap_err();

        assert_eq!(error.rollback_status, RollbackStatus::Failed);
        proxy.shutdown_session().await.unwrap();
        assert!(runner
            .state
            .lock()
            .unwrap()
            .manual
            .values()
            .all(|value| !value.enabled));
    }

    #[tokio::test]
    async fn recovery_state_is_not_reconciled_before_explicit_apply() {
        let runner = FakeRunner::with_services(&["Wi-Fi"]);
        let proxy = SystemProxyState::with_runner(runner.clone());
        let failing_runner = runner.clone();
        proxy
            .apply_and_persist(settings("manual"), 7890, move || {
                failing_runner.fail_once("-getproxybypassdomains");
                Err("injected config write failure".into())
            })
            .await
            .unwrap_err();
        let recovery_snapshot = proxy.snapshot().await;
        assert!(!recovery_snapshot.enabled);
        assert!(recovery_snapshot.recovering);
        let set_count = runner
            .commands()
            .iter()
            .filter(|args| {
                args.first()
                    .is_some_and(|action| action.starts_with("-set"))
            })
            .count();
        runner
            .state
            .lock()
            .unwrap()
            .services
            .push("Ethernet".into());

        proxy.reconcile(false).await.unwrap();
        proxy.reconcile(true).await.unwrap();

        assert_eq!(
            runner
                .commands()
                .iter()
                .filter(|args| args
                    .first()
                    .is_some_and(|action| action.starts_with("-set")))
                .count(),
            set_count
        );
        {
            let state = runner.state.lock().unwrap();
            for target in ["webproxy", "securewebproxy", "socksfirewallproxy"] {
                assert!(!state.manual[&("Wi-Fi".into(), target.into())].enabled);
            }
        }

        proxy.shutdown_session().await.unwrap();
        assert_eq!(
            runner
                .state
                .lock()
                .unwrap()
                .bypass
                .get("Wi-Fi")
                .cloned()
                .unwrap_or_default(),
            Vec::<String>::new()
        );
    }

    #[tokio::test]
    async fn failed_initial_auto_persistence_keeps_pac_until_recovery_shutdown() {
        let runner = FakeRunner::with_services(&["Wi-Fi"]);
        let proxy = SystemProxyState::with_runner(runner.clone());
        let failing_runner = runner.clone();

        let error = proxy
            .apply_and_persist(settings("auto"), 7890, move || {
                failing_runner.fail_once("-getautoproxyurl");
                Err("injected config write failure".into())
            })
            .await
            .unwrap_err();

        assert_eq!(error.rollback_status, RollbackStatus::Failed);
        let pac_port = proxy.snapshot().await.pac_port.unwrap();
        let response = reqwest::get(format!("http://127.0.0.1:{pac_port}/pac"))
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);

        proxy.shutdown_session().await.unwrap();
        assert_eq!(proxy.pac.port().await, None);
        assert!(runner
            .state
            .lock()
            .unwrap()
            .auto
            .values()
            .all(|value| !value.enabled));
    }

    #[tokio::test]
    async fn failed_initial_manual_apply_and_rollback_retains_partial_ownership() {
        let runner = FakeRunner::with_services(&["Wi-Fi"]);
        let proxy = SystemProxyState::with_runner(runner.clone());
        runner.fail_sequence(&["-setsecurewebproxy", "-getwebproxy"]);

        let error = proxy
            .apply_and_persist(settings("manual"), 7890, || Ok(json!({})))
            .await
            .unwrap_err();

        assert_eq!(error.code, "networkSetupFailed");
        assert_eq!(error.rollback_status, RollbackStatus::Failed);
        proxy.shutdown_session().await.unwrap();
        assert!(runner
            .state
            .lock()
            .unwrap()
            .manual
            .values()
            .all(|value| !value.enabled));
    }

    #[tokio::test]
    async fn failed_initial_auto_apply_and_rollback_keeps_pac_for_shutdown() {
        let runner = FakeRunner::with_services(&["Wi-Fi"]);
        let proxy = SystemProxyState::with_runner(runner.clone());
        runner.fail_sequence(&["-setautoproxystate", "-getautoproxyurl"]);

        let error = proxy
            .apply_and_persist(settings("auto"), 7890, || Ok(json!({})))
            .await
            .unwrap_err();

        assert_eq!(error.code, "networkSetupFailed");
        assert_eq!(error.rollback_status, RollbackStatus::Failed);
        let pac_port = proxy.snapshot().await.pac_port.unwrap();
        let response = reqwest::get(format!("http://127.0.0.1:{pac_port}/pac"))
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);

        proxy.shutdown_session().await.unwrap();
        assert_eq!(proxy.pac.port().await, None);
        assert!(runner
            .state
            .lock()
            .unwrap()
            .auto
            .values()
            .all(|value| !value.enabled));
    }

    #[tokio::test]
    async fn shutdown_cleanup_continues_after_one_service_read_fails() {
        let runner = FakeRunner::with_services(&["Wi-Fi", "USB LAN"]);
        let proxy = SystemProxyState::with_runner(runner.clone());
        proxy
            .apply_and_persist(settings("manual"), 7890, || Ok(json!({})))
            .await
            .unwrap();
        {
            let mut state = runner.state.lock().unwrap();
            state.commands.clear();
        }
        runner.fail_service("USB LAN");

        let error = proxy.shutdown_session().await.unwrap_err();

        assert_eq!(error.code, "shutdownFailed");
        let state = runner.state.lock().unwrap();
        for target in ["webproxy", "securewebproxy", "socksfirewallproxy"] {
            assert!(!state.manual[&("Wi-Fi".into(), target.into())].enabled);
        }
        assert!(state
            .commands
            .iter()
            .filter(|args| { args.get(1).is_some_and(|service| service == "USB LAN") })
            .all(|args| args
                .first()
                .is_some_and(|action| action.starts_with("-get"))));
    }

    #[tokio::test]
    async fn disable_cleanup_keeps_successes_when_one_service_read_fails() {
        let runner = FakeRunner::with_services(&["Wi-Fi", "USB LAN"]);
        let proxy = SystemProxyState::with_runner(runner.clone());
        proxy
            .apply_and_persist(settings("manual"), 7890, || Ok(json!({})))
            .await
            .unwrap();
        runner.fail_service("USB LAN");
        runner.state.lock().unwrap().commands.clear();
        let mut disabled = settings("manual");
        disabled.enable = false;

        let error = proxy
            .apply_and_persist(disabled, 7890, || Ok(json!({})))
            .await
            .unwrap_err();

        assert_eq!(error.code, "transitionFailed");
        let state = runner.state.lock().unwrap();
        for target in ["webproxy", "securewebproxy", "socksfirewallproxy"] {
            assert!(!state.manual[&("Wi-Fi".into(), target.into())].enabled);
        }
        assert!(state
            .commands
            .iter()
            .filter(|args| args.get(1).is_some_and(|service| service == "USB LAN"))
            .all(|args| args
                .first()
                .is_some_and(|action| action.starts_with("-get"))));
    }

    #[tokio::test]
    async fn auto_to_manual_persistence_failure_keeps_old_pac_url_available() {
        let runner = FakeRunner::with_services(&["Wi-Fi"]);
        let proxy = SystemProxyState::with_runner(runner);
        let (auto_snapshot, _) = proxy
            .apply_and_persist(settings("auto"), 7890, || Ok(json!({})))
            .await
            .unwrap();
        let pac_port = auto_snapshot.pac_port.unwrap();
        let pac_url = format!("http://127.0.0.1:{pac_port}/pac");

        let error = proxy
            .apply_and_persist(settings("manual"), 7890, || {
                Err("injected config write failure".into())
            })
            .await
            .unwrap_err();

        assert_eq!(error.code, "configPersistenceFailed");
        assert_eq!(proxy.snapshot().await.mode.as_deref(), Some("auto"));
        assert_eq!(proxy.snapshot().await.pac_port, Some(pac_port));
        let response = reqwest::get(&pac_url).await.unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        assert!(response.text().await.unwrap().contains("127.0.0.1:7890"));
        proxy.pac.stop().await;
    }

    #[tokio::test]
    async fn auto_to_disabled_persistence_failure_keeps_old_pac_url_available() {
        let runner = FakeRunner::with_services(&["Wi-Fi"]);
        let proxy = SystemProxyState::with_runner(runner);
        let (auto_snapshot, _) = proxy
            .apply_and_persist(settings("auto"), 7890, || Ok(json!({})))
            .await
            .unwrap();
        let pac_port = auto_snapshot.pac_port.unwrap();
        let pac_url = format!("http://127.0.0.1:{pac_port}/pac");
        let mut disabled = settings("auto");
        disabled.enable = false;

        let error = proxy
            .apply_and_persist(disabled, 7890, || {
                Err("injected config write failure".into())
            })
            .await
            .unwrap_err();

        assert_eq!(error.code, "configPersistenceFailed");
        assert_eq!(proxy.snapshot().await.mode.as_deref(), Some("auto"));
        assert_eq!(proxy.snapshot().await.pac_port, Some(pac_port));
        let response = reqwest::get(&pac_url).await.unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        proxy.pac.stop().await;
    }

    #[tokio::test]
    async fn shutdown_session_only_cleans_values_still_owned_by_this_session() {
        let runner = FakeRunner::with_services(&["Wi-Fi"]);
        let proxy = SystemProxyState::with_runner(runner.clone());
        proxy
            .apply_and_persist(settings("manual"), 7890, || Ok(json!({})))
            .await
            .unwrap();
        {
            let mut state = runner.state.lock().unwrap();
            let web = state
                .manual
                .get_mut(&("Wi-Fi".into(), "webproxy".into()))
                .unwrap();
            web.host = "external.proxy".into();
            state
                .bypass
                .insert("Wi-Fi".into(), vec!["external.example".into()]);
        }

        let snapshot = proxy.shutdown_session().await.unwrap();

        assert!(!snapshot.enabled);
        assert_eq!(snapshot.pac_port, None);
        let state = runner.state.lock().unwrap();
        let web = &state.manual[&("Wi-Fi".into(), "webproxy".into())];
        assert!(web.enabled);
        assert_eq!(web.host, "external.proxy");
        assert!(!state.manual[&("Wi-Fi".into(), "securewebproxy".into())].enabled);
        assert!(!state.manual[&("Wi-Fi".into(), "socksfirewallproxy".into())].enabled);
        assert_eq!(state.bypass["Wi-Fi"], vec!["external.example"]);
    }

    #[tokio::test]
    async fn shutdown_session_stops_pac_even_when_proxy_cleanup_fails() {
        let runner = FakeRunner::with_services(&["Wi-Fi"]);
        let proxy = SystemProxyState::with_runner(runner.clone());
        let (snapshot, _) = proxy
            .apply_and_persist(settings("auto"), 7890, || Ok(json!({})))
            .await
            .unwrap();
        let pac_port = snapshot.pac_port.unwrap();
        runner.fail_once("-getautoproxyurl");

        let error = proxy.shutdown_session().await.unwrap_err();

        assert_eq!(error.code, "shutdownFailed");
        assert_eq!(proxy.pac.port().await, None);
        assert!(reqwest::get(format!("http://127.0.0.1:{pac_port}/pac"))
            .await
            .is_err());
    }

    #[tokio::test]
    async fn ordinary_reconcile_only_applies_configuration_to_new_services() {
        let runner = FakeRunner::with_services(&["Wi-Fi"]);
        let proxy = SystemProxyState::with_runner(runner.clone());
        proxy
            .apply_and_persist(settings("manual"), 7890, || Ok(json!({})))
            .await
            .unwrap();
        {
            let mut state = runner.state.lock().unwrap();
            let secure = state
                .manual
                .get_mut(&("Wi-Fi".into(), "securewebproxy".into()))
                .unwrap();
            secure.host = "external.proxy".into();
            secure.port = 8181;
            state.services.push("Ethernet".into());
            state.commands.clear();
        }

        let snapshot = proxy.reconcile(false).await.unwrap();

        assert_eq!(snapshot.services, vec!["Wi-Fi", "Ethernet"]);
        let state = runner.state.lock().unwrap();
        let secure = &state.manual[&("Wi-Fi".into(), "securewebproxy".into())];
        assert_eq!(secure.host, "external.proxy");
        assert_eq!(secure.port, 8181);
        for target in ["webproxy", "securewebproxy", "socksfirewallproxy"] {
            let value = &state.manual[&("Ethernet".into(), target.into())];
            assert!(value.enabled);
            assert_eq!(value.host, "127.0.0.1");
            assert_eq!(value.port, 7890);
        }
        assert!(state
            .commands
            .iter()
            .filter(|args| {
                args.first()
                    .is_some_and(|action| action.starts_with("-set"))
            })
            .all(|args| args.get(1).is_some_and(|service| service == "Ethernet")));
    }

    #[tokio::test]
    async fn shutdown_closes_gate_before_waiting_for_transition_lock() {
        let runner = FakeRunner::with_services(&["Wi-Fi"]);
        let proxy = Arc::new(SystemProxyState::with_runner(runner.clone()));
        proxy
            .apply_and_persist(settings("manual"), 7890, || Ok(json!({})))
            .await
            .unwrap();
        let transition = proxy.transition_lock.lock().await;
        let queued_apply = {
            let proxy = Arc::clone(&proxy);
            tokio::spawn(async move {
                proxy
                    .apply_and_persist(settings("auto"), 7890, || Ok(json!({})))
                    .await
            })
        };
        tokio::task::yield_now().await;
        let shutdown = {
            let proxy = Arc::clone(&proxy);
            tokio::spawn(async move { proxy.shutdown_session().await })
        };
        while !proxy.is_closing() {
            tokio::task::yield_now().await;
        }
        drop(transition);

        let error = queued_apply.await.unwrap().unwrap_err();
        assert_eq!(error.code, "shuttingDown");
        let snapshot = shutdown.await.unwrap().unwrap();
        assert!(!snapshot.enabled);
        assert!(!snapshot.recovering);
        assert_eq!(snapshot.pac_port, None);
        assert!(runner
            .state
            .lock()
            .unwrap()
            .manual
            .values()
            .all(|value| !value.enabled));
    }

    #[tokio::test]
    async fn shutdown_waits_for_queued_restore_task_before_final_cleanup() {
        let runner = FakeRunner::with_services(&["Wi-Fi"]);
        let proxy = Arc::new(SystemProxyState::with_runner(runner.clone()));
        let transition = proxy.transition_lock.lock().await;
        let restore_error = Arc::new(StdMutex::new(None));
        let restore_task = {
            let proxy = Arc::clone(&proxy);
            let restore_error = Arc::clone(&restore_error);
            tokio::spawn(async move {
                let error = proxy
                    .apply_and_persist(settings("manual"), 7890, || Ok(json!({})))
                    .await
                    .unwrap_err();
                *restore_error.lock().unwrap() = Some(error.code);
            })
        };
        *proxy.restore_task.lock().unwrap() = Some(restore_task);
        tokio::task::yield_now().await;
        let shutdown = {
            let proxy = Arc::clone(&proxy);
            tokio::spawn(async move { proxy.shutdown_session().await })
        };
        while !proxy.is_closing() {
            tokio::task::yield_now().await;
        }
        drop(transition);

        let snapshot = shutdown.await.unwrap().unwrap();
        assert_eq!(
            restore_error.lock().unwrap().as_deref(),
            Some("shuttingDown")
        );
        assert!(!snapshot.enabled);
        assert_eq!(snapshot.pac_port, None);
        assert!(runner.state.lock().unwrap().commands.is_empty());
    }

    #[tokio::test]
    async fn resume_reapplies_only_mutations_that_returned_exactly_to_before() {
        let runner = FakeRunner::with_services(&["Wi-Fi"]);
        let proxy = SystemProxyState::with_runner(runner.clone());
        proxy
            .apply_and_persist(settings("manual"), 7890, || Ok(json!({})))
            .await
            .unwrap();
        {
            let mut state = runner.state.lock().unwrap();
            *state
                .manual
                .get_mut(&("Wi-Fi".into(), "webproxy".into()))
                .unwrap() = FakeProxy::default();
            *state
                .manual
                .get_mut(&("Wi-Fi".into(), "securewebproxy".into()))
                .unwrap() = FakeProxy {
                enabled: false,
                host: "external.proxy".into(),
                port: 8181,
            };
            state
                .bypass
                .insert("Wi-Fi".into(), vec!["external.example".into()]);
        }

        proxy.reconcile(true).await.unwrap();

        let state = runner.state.lock().unwrap();
        let web = &state.manual[&("Wi-Fi".into(), "webproxy".into())];
        assert!(web.enabled);
        assert_eq!(web.host, "127.0.0.1");
        assert_eq!(web.port, 7890);
        let secure = &state.manual[&("Wi-Fi".into(), "securewebproxy".into())];
        assert!(!secure.enabled);
        assert_eq!(secure.host, "external.proxy");
        assert_eq!(secure.port, 8181);
        assert_eq!(state.bypass["Wi-Fi"], vec!["external.example"]);
    }

    #[tokio::test]
    async fn transition_lock_serializes_concurrent_changes() {
        let runner = FakeRunner::with_services(&["Wi-Fi"]);
        let proxy = Arc::new(SystemProxyState::with_runner(runner.clone()));
        let first = {
            let proxy = Arc::clone(&proxy);
            tokio::spawn(async move {
                proxy
                    .apply_and_persist(settings("manual"), 7890, || Ok(json!({})))
                    .await
            })
        };
        let second = {
            let proxy = Arc::clone(&proxy);
            tokio::spawn(async move {
                proxy
                    .apply_and_persist(settings("auto"), 7890, || Ok(json!({})))
                    .await
            })
        };
        first.await.unwrap().unwrap();
        second.await.unwrap().unwrap();
        assert_eq!(proxy.snapshot().await.mode.as_deref(), Some("auto"));
        assert!(runner.commands().len() > 10);
        proxy.pac.stop().await;
    }
}
