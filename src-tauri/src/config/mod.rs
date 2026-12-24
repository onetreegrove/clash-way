use crate::migration::MigrationConfigGate;
use serde_json::Value;
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
};
use tauri::{AppHandle, Emitter, State};

#[derive(Clone, Copy, Debug)]
pub enum ConfigKind {
    App,
    Mihomo,
    ProfileIndex,
    OverrideIndex,
}

impl ConfigKind {
    fn relative_path(self) -> &'static str {
        match self {
            Self::App => "config/app.yaml",
            Self::Mihomo => "config/mihomo.yaml",
            Self::ProfileIndex => "profiles/index.yaml",
            Self::OverrideIndex => "overrides/index.yaml",
        }
    }

    pub(crate) fn default_yaml(self) -> &'static str {
        match self {
            Self::App => include_str!("default-app.yaml"),
            Self::Mihomo => include_str!("default-mihomo.yaml"),
            Self::ProfileIndex => include_str!("default-profile-index.yaml"),
            Self::OverrideIndex => include_str!("default-override-index.yaml"),
        }
    }
}

pub struct ConfigStore {
    root: PathBuf,
    write_lock: Mutex<()>,
    migration_gate: Option<MigrationConfigGate>,
    #[cfg(test)]
    fail_next_atomic_write: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    fail_scheduled_atomic_writes: Mutex<u64>,
}

impl ConfigStore {
    pub fn new(root: PathBuf) -> Self {
        Self::with_migration_gate(root, None)
    }

    pub(crate) fn new_with_migration_gate(
        root: PathBuf,
        migration_gate: MigrationConfigGate,
    ) -> Self {
        Self::with_migration_gate(root, Some(migration_gate))
    }

    fn with_migration_gate(root: PathBuf, migration_gate: Option<MigrationConfigGate>) -> Self {
        Self {
            root,
            write_lock: Mutex::new(()),
            migration_gate,
            #[cfg(test)]
            fail_next_atomic_write: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            fail_scheduled_atomic_writes: Mutex::new(0),
        }
    }

    pub fn get(&self, kind: ConfigKind) -> Result<Value, String> {
        let _lock = self.lock()?;
        self.get_or_initialize(kind)
    }

    fn get_if_present(&self, kind: ConfigKind) -> Result<Option<Value>, String> {
        let _lock = self.lock()?;
        let path = self.path_for(kind);
        match fs::read_to_string(&path) {
            Ok(contents) => parse_yaml(&contents, &path)
                .and_then(|value| normalize_for_read(kind, value))
                .map(Some),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(format!("failed to read {}: {error}", path.display())),
        }
    }

    pub fn set(&self, kind: ConfigKind, config: Value) -> Result<Value, String> {
        ensure_object(&config, "configuration")?;
        let _lock = self.lock()?;
        self.validate_existing_for_set(kind)?;
        self.ensure_missing_config_can_be_initialized(kind)?;
        self.write_value(kind, &config)?;
        Ok(config)
    }

    pub fn patch(&self, kind: ConfigKind, mut patch: Value) -> Result<Value, String> {
        if !matches!(kind, ConfigKind::App | ConfigKind::Mihomo) {
            return Err("patch is only supported for app and mihomo configuration".into());
        }
        ensure_object(&patch, "patch")?;
        if matches!(kind, ConfigKind::Mihomo) {
            remove_non_numeric_mihomo_ports(&mut patch);
        }

        let _lock = self.lock()?;
        let current = self.get_or_initialize(kind)?;
        ensure_object(&current, "stored configuration")?;
        let merged = match kind {
            ConfigKind::App => merge_app(current, patch)?,
            ConfigKind::Mihomo => merge_mihomo(current, patch)?,
            ConfigKind::ProfileIndex | ConfigKind::OverrideIndex => unreachable!(),
        };
        self.write_value(kind, &merged)?;
        Ok(merged)
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, ()>, String> {
        self.write_lock
            .lock()
            .map_err(|_| "configuration lock was poisoned".to_string())
    }

    fn get_or_initialize(&self, kind: ConfigKind) -> Result<Value, String> {
        let path = self.path_for(kind);
        match fs::read_to_string(&path) {
            Ok(contents) => {
                parse_yaml(&contents, &path).and_then(|value| normalize_for_read(kind, value))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                self.ensure_missing_config_can_be_initialized(kind)?;
                let default = kind.default_yaml();
                let value = parse_yaml(default, &path)?;
                self.write_yaml_atomically(&path, default.as_bytes())?;
                Ok(value)
            }
            Err(error) => Err(format!("failed to read {}: {error}", path.display())),
        }
    }

    fn validate_existing_for_set(&self, kind: ConfigKind) -> Result<(), String> {
        let path = self.path_for(kind);
        match fs::read_to_string(&path) {
            Ok(contents) => {
                parse_yaml(&contents, &path)?;
                Ok(())
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("failed to read {}: {error}", path.display())),
        }
    }

    fn write_value(&self, kind: ConfigKind, value: &Value) -> Result<(), String> {
        let value = normalize_for_write(kind, value.clone())?;
        let serialized = serde_yaml::to_string(&value).map_err(|error| {
            format!(
                "failed to serialize {} configuration: {error}",
                kind.relative_path()
            )
        })?;
        self.write_yaml_atomically(&self.path_for(kind), serialized.as_bytes())
    }

    fn path_for(&self, kind: ConfigKind) -> PathBuf {
        self.root.join(kind.relative_path())
    }

    fn ensure_missing_config_can_be_initialized(&self, kind: ConfigKind) -> Result<(), String> {
        if self.path_for(kind).exists() {
            return Ok(());
        }
        match &self.migration_gate {
            Some(gate) => gate.allow_missing_config_initialization(),
            None => Ok(()),
        }
    }

    fn write_yaml_atomically(&self, destination: &Path, contents: &[u8]) -> Result<(), String> {
        let parent = destination.parent().ok_or_else(|| {
            format!(
                "configuration path has no parent: {}",
                destination.display()
            )
        })?;
        fs::create_dir_all(parent)
            .map_err(|error| format!("failed to create {}: {error}", parent.display()))?;

        let (temporary, mut file) = create_temporary_file(destination)?;
        let result = (|| {
            file.write_all(contents)
                .map_err(|error| format!("failed to write {}: {error}", temporary.display()))?;
            file.sync_all()
                .map_err(|error| format!("failed to sync {}: {error}", temporary.display()))?;

            #[cfg(test)]
            if self
                .fail_next_atomic_write
                .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                return Err("injected atomic write failure".to_string());
            }

            #[cfg(test)]
            {
                let mut schedule = self.fail_scheduled_atomic_writes.lock().unwrap();
                let fail = *schedule & 1 == 1;
                *schedule >>= 1;
                if fail {
                    return Err("injected scheduled atomic write failure".to_string());
                }
            }

            fs::rename(&temporary, destination).map_err(|error| {
                format!(
                    "failed to replace {} with {}: {error}",
                    destination.display(),
                    temporary.display()
                )
            })
        })();

        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result
    }

    #[cfg(test)]
    fn fail_next_atomic_write_for_test(&self) {
        self.fail_next_atomic_write
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    #[cfg(test)]
    fn fail_atomic_write_attempts_for_test(&self, attempts: &[usize]) {
        let schedule = attempts.iter().fold(0_u64, |schedule, attempt| {
            assert!((1..=64).contains(attempt));
            schedule | (1_u64 << (attempt - 1))
        });
        *self.fail_scheduled_atomic_writes.lock().unwrap() = schedule;
    }
}

pub struct ConfigState {
    store: ConfigStore,
    command_lock: Mutex<()>,
    app_revision: AtomicU64,
    mihomo_revision: AtomicU64,
}

#[cfg(any(test, target_os = "macos"))]
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CompositeConfigCommit {
    pub(crate) mihomo_config: Value,
    pub(crate) mihomo_revision: u64,
    pub(crate) app_config: Option<Value>,
    pub(crate) app_revision: u64,
}

#[cfg(any(test, target_os = "macos"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ConfigPersistenceError {
    pub(crate) message: String,
    pub(crate) uncertain: bool,
}

#[cfg(any(test, target_os = "macos"))]
impl ConfigPersistenceError {
    fn certain(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            uncertain: false,
        }
    }
}

#[cfg(any(test, target_os = "macos"))]
impl std::fmt::Display for ConfigPersistenceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

#[cfg(any(test, target_os = "macos"))]
impl std::error::Error for ConfigPersistenceError {}

impl ConfigState {
    pub fn new(root: PathBuf) -> Self {
        Self {
            store: ConfigStore::new(root),
            command_lock: Mutex::new(()),
            app_revision: AtomicU64::new(0),
            mihomo_revision: AtomicU64::new(0),
        }
    }

    pub fn new_with_migration_gate(root: PathBuf, migration_gate: MigrationConfigGate) -> Self {
        Self {
            store: ConfigStore::new_with_migration_gate(root, migration_gate),
            command_lock: Mutex::new(()),
            app_revision: AtomicU64::new(0),
            mihomo_revision: AtomicU64::new(0),
        }
    }

    fn lock_mutations(&self) -> Result<std::sync::MutexGuard<'_, ()>, String> {
        self.command_lock
            .lock()
            .map_err(|_| "configuration command lock was poisoned".to_string())
    }

    pub(crate) fn controlled_mihomo_config(&self) -> Result<Value, String> {
        let _command_lock = self.lock_mutations()?;
        self.store.get(ConfigKind::Mihomo)
    }

    #[allow(dead_code)] // Consumed by the Task 3 TUN transaction layer.
    pub(crate) fn controlled_mihomo_config_with_revision(&self) -> Result<(Value, u64), String> {
        let _command_lock = self.lock_mutations()?;
        let config = self.store.get(ConfigKind::Mihomo)?;
        Ok((config, self.mihomo_revision.load(Ordering::SeqCst)))
    }

    #[cfg(any(test, target_os = "macos"))]
    pub(crate) fn controlled_mihomo_config_if_present(&self) -> Result<Option<Value>, String> {
        let _command_lock = self.lock_mutations()?;
        self.store.get_if_present(ConfigKind::Mihomo)
    }

    pub(crate) fn patch_controlled_mihomo_config(
        &self,
        patch: Value,
    ) -> Result<(Value, u64), String> {
        let _command_lock = self.lock_mutations()?;
        let config = self.store.patch(ConfigKind::Mihomo, patch)?;
        let revision = self.mihomo_revision.fetch_add(1, Ordering::SeqCst) + 1;
        Ok((config, revision))
    }

    #[allow(dead_code)] // Consumed by the Task 3 TUN transaction layer.
    pub(crate) fn patch_controlled_mihomo_config_if_revision(
        &self,
        patch: Value,
        expected_revision: u64,
    ) -> Result<Option<(Value, u64)>, String> {
        let _command_lock = self.lock_mutations()?;
        if self.mihomo_revision.load(Ordering::SeqCst) != expected_revision {
            return Ok(None);
        }
        let config = self.store.patch(ConfigKind::Mihomo, patch)?;
        let revision = self.mihomo_revision.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(Some((config, revision)))
    }

    #[allow(dead_code)] // Consumed by the Task 3 TUN transaction layer.
    pub(crate) fn set_controlled_mihomo_config_if_revision(
        &self,
        candidate: Value,
        expected_revision: u64,
    ) -> Result<Option<(Value, u64)>, String> {
        let _command_lock = self.lock_mutations()?;
        if self.mihomo_revision.load(Ordering::SeqCst) != expected_revision {
            return Ok(None);
        }
        let config = self.store.set(ConfigKind::Mihomo, candidate)?;
        let revision = self.mihomo_revision.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(Some((config, revision)))
    }

    /// Commits the controlled Mihomo candidate and optional app-level DNS
    /// preference under one synchronous mutation lock. Revisions advance only
    /// after every requested file write has completed.
    #[cfg(any(test, target_os = "macos"))]
    pub(crate) fn set_controlled_mihomo_and_auto_dns_if_revisions(
        &self,
        candidate: Value,
        auto_set_dns: Option<bool>,
        expected_mihomo_revision: u64,
        expected_app_revision: u64,
    ) -> Result<Option<CompositeConfigCommit>, ConfigPersistenceError> {
        ensure_object(&candidate, "controlled Mihomo configuration")
            .map_err(ConfigPersistenceError::certain)?;
        let _command_lock = self
            .lock_mutations()
            .map_err(ConfigPersistenceError::certain)?;
        if self.mihomo_revision.load(Ordering::SeqCst) != expected_mihomo_revision
            || (auto_set_dns.is_some()
                && self.app_revision.load(Ordering::SeqCst) != expected_app_revision)
        {
            return Ok(None);
        }

        if auto_set_dns.is_none() {
            let mihomo_config = self
                .store
                .set(ConfigKind::Mihomo, candidate)
                .map_err(ConfigPersistenceError::certain)?;
            let mihomo_revision = self.mihomo_revision.fetch_add(1, Ordering::SeqCst) + 1;
            return Ok(Some(CompositeConfigCommit {
                mihomo_config,
                mihomo_revision,
                app_config: None,
                app_revision: self.app_revision.load(Ordering::SeqCst),
            }));
        }

        let previous_mihomo = self
            .store
            .get(ConfigKind::Mihomo)
            .map_err(ConfigPersistenceError::certain)?;
        let mihomo_config = self
            .store
            .set(ConfigKind::Mihomo, candidate)
            .map_err(ConfigPersistenceError::certain)?;
        let app_config = match self.store.patch(
            ConfigKind::App,
            serde_json::json!({ "autoSetDNS": auto_set_dns }),
        ) {
            Ok(config) => config,
            Err(persistence_error) => {
                return match self.store.set(ConfigKind::Mihomo, previous_mihomo) {
                    Ok(_) => Err(ConfigPersistenceError::certain(format!(
                        "failed to persist app configuration after writing controlled Mihomo configuration; the controlled configuration was restored: {persistence_error}"
                    ))),
                    Err(rollback_error) => Err(ConfigPersistenceError {
                        message: format!(
                            "failed to persist app configuration after writing controlled Mihomo configuration: {persistence_error}; additionally failed to restore the previous controlled Mihomo configuration: {rollback_error}"
                        ),
                        uncertain: true,
                    }),
                };
            }
        };

        let mihomo_revision = self.mihomo_revision.fetch_add(1, Ordering::SeqCst) + 1;
        let app_revision = self.app_revision.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(Some(CompositeConfigCommit {
            mihomo_config,
            mihomo_revision,
            app_config: Some(app_config),
            app_revision,
        }))
    }

    pub(crate) fn app_config(&self) -> Result<Value, String> {
        self.store.get(ConfigKind::App)
    }

    pub(crate) fn app_config_with_revision(&self) -> Result<(Value, u64), String> {
        let _command_lock = self.lock_mutations()?;
        let config = self.store.get(ConfigKind::App)?;
        Ok((config, self.app_revision.load(Ordering::SeqCst)))
    }
    pub(crate) fn patch_app_config_value(&self, patch: Value) -> Result<Value, String> {
        let _command_lock = self.lock_mutations()?;
        let config = self.store.patch(ConfigKind::App, patch)?;
        self.app_revision.fetch_add(1, Ordering::SeqCst);
        Ok(config)
    }

    pub(crate) fn patch_app_config_if_revision(
        &self,
        patch: Value,
        expected_revision: u64,
    ) -> Result<Option<Value>, String> {
        let _command_lock = self.lock_mutations()?;
        if self.app_revision.load(Ordering::SeqCst) != expected_revision {
            return Ok(None);
        }
        let config = self.store.patch(ConfigKind::App, patch)?;
        self.app_revision.fetch_add(1, Ordering::SeqCst);
        Ok(Some(config))
    }

    pub(crate) fn backup_settings(&self) -> Result<(Value, Value), String> {
        let _command = self.lock_mutations()?;
        Ok((
            self.store.get(ConfigKind::App)?,
            self.store.get(ConfigKind::Mihomo)?,
        ))
    }

    pub(crate) fn commit_restore(
        &self,
        write: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        let _command = self.lock_mutations()?;
        let _store = self.store.lock()?;
        if let Some(gate) = &self.store.migration_gate {
            gate.allow_missing_config_initialization()?;
        }
        if self.store.get_or_initialize(ConfigKind::App)?["sysProxy"]["enable"] == true {
            return Err("Disable system proxy before restoring".into());
        }
        write()?;
        self.app_revision.fetch_add(1, Ordering::SeqCst);
        self.mihomo_revision.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    pub(crate) fn override_index(&self) -> Result<Value, String> {
        Ok(self
            .store
            .get_if_present(ConfigKind::OverrideIndex)?
            .unwrap_or_else(|| serde_json::json!({"items":[]})))
    }

    pub(crate) fn profile_index(&self) -> Result<Value, String> {
        self.store.get(ConfigKind::ProfileIndex)
    }

    // Caller owns the profile lifecycle lock. Keep the two files behind the
    // same store lock and reuse the backup journal for crash-safe publication.
    #[cfg(windows)]
    pub(crate) fn publish_profile_pair(
        &self,
        index: &Value,
        companion: String,
        contents: String,
    ) -> Result<(), String> {
        if companion.eq_ignore_ascii_case(ConfigKind::ProfileIndex.relative_path()) {
            return Err("Reserved profile name".into());
        }
        let _store = self.store.lock()?;
        for kind in [ConfigKind::ProfileIndex, ConfigKind::OverrideIndex] {
            if matches!(kind, ConfigKind::OverrideIndex) && companion != kind.relative_path() {
                continue;
            }
            self.store.validate_existing_for_set(kind)?;
            self.store.ensure_missing_config_can_be_initialized(kind)?;
        }
        let yaml = serde_yaml::to_string(index).map_err(|e| e.to_string())?;
        crate::profiles::backup::publish(
            &self.store.root,
            &std::collections::BTreeMap::from([
                ("profiles/index.yaml".to_string(), Some(yaml)),
                (companion, Some(contents)),
            ]),
        )
    }

    pub(crate) fn set_profile_index(&self, config: Value) -> Result<Value, String> {
        self.store.set(ConfigKind::ProfileIndex, config)
    }

    #[cfg(test)]
    pub(crate) fn fail_next_atomic_write_for_test(&self) {
        self.store.fail_next_atomic_write_for_test();
    }

    #[cfg(test)]
    pub(crate) fn fail_atomic_write_attempts_for_test(&self, attempts: &[usize]) {
        self.store.fail_atomic_write_attempts_for_test(attempts);
    }
}

pub(crate) fn merge_mihomo_values(mut base: Value, patch: Value) -> Result<Value, String> {
    ensure_object(&base, "Mihomo configuration")?;
    ensure_object(&patch, "Mihomo configuration patch")?;
    deep_merge(&mut base, patch);
    Ok(base)
}

#[tauri::command]
pub fn get_app_config(state: State<'_, ConfigState>) -> Result<Value, String> {
    state.store.get(ConfigKind::App)
}

#[tauri::command]
pub fn patch_app_config(
    app: AppHandle,
    state: State<'_, ConfigState>,
    patch: Value,
) -> Result<Value, String> {
    #[cfg(windows)]
    if patch.get("sysProxy").is_some() {
        return Err("Save system proxy settings through the proxy settings page.".into());
    }
    let config = state.patch_app_config_value(patch)?;
    app.emit("config://app-changed", config.clone())
        .map_err(|error| format!("failed to emit app configuration change: {error}"))?;
    Ok(config)
}

#[tauri::command]
pub fn get_controled_mihomo_config(state: State<'_, ConfigState>) -> Result<Value, String> {
    Ok(public_mihomo_config(state.controlled_mihomo_config()?))
}

#[tauri::command]
pub fn patch_controled_mihomo_config(
    app: AppHandle,
    state: State<'_, ConfigState>,
    patch: Value,
) -> Result<Value, String> {
    reject_public_mihomo_secret(&patch)?;
    #[cfg(windows)]
    if patch.get("mixed-port").is_some() {
        return Err("Change the mixed port through the core settings page.".into());
    }
    let (config, _) = state.patch_controlled_mihomo_config(patch)?;
    let public_config = public_mihomo_config(config);
    app.emit("config://mihomo-changed", public_config.clone())
        .map_err(|error| format!("failed to emit mihomo configuration change: {error}"))?;
    Ok(public_config)
}

#[tauri::command]
pub fn get_profile_config(state: State<'_, ConfigState>) -> Result<Value, String> {
    state.store.get(ConfigKind::ProfileIndex)
}

#[tauri::command]
pub fn get_override_config(
    state: State<'_, ConfigState>,
    profiles: State<'_, crate::profiles::ProfileState>,
) -> Result<Value, String> {
    profiles.editable_overrides(
        state.store.get(ConfigKind::OverrideIndex)?,
        state.profile_index()?["current"].as_str(),
    )
}

pub(crate) fn public_mihomo_config(mut config: Value) -> Value {
    if let Some(object) = config.as_object_mut() {
        object.remove("secret");
    }
    config
}

fn reject_public_mihomo_secret(patch: &Value) -> Result<(), String> {
    if patch.get("secret").is_some() {
        return Err(
            "Mihomo controller secret is managed internally and cannot be changed by the renderer"
                .into(),
        );
    }
    Ok(())
}

pub mod runtime;

fn parse_yaml(contents: &str, path: &Path) -> Result<Value, String> {
    serde_yaml::from_str(contents)
        .map_err(|error| format!("failed to parse {}: {error}", path.display()))
}

fn ensure_object(value: &Value, name: &str) -> Result<(), String> {
    if value.is_object() {
        Ok(())
    } else {
        Err(format!("{name} must be a JSON object"))
    }
}

fn normalize_for_read(kind: ConfigKind, value: Value) -> Result<Value, String> {
    match kind {
        ConfigKind::App | ConfigKind::Mihomo => merge_with_default(kind, value),
        ConfigKind::ProfileIndex | ConfigKind::OverrideIndex => Ok(normalize_index(value)),
    }
}

fn normalize_for_write(kind: ConfigKind, value: Value) -> Result<Value, String> {
    match kind {
        ConfigKind::Mihomo => merge_with_default(kind, value),
        ConfigKind::App | ConfigKind::ProfileIndex | ConfigKind::OverrideIndex => Ok(value),
    }
}

fn merge_with_default(kind: ConfigKind, value: Value) -> Result<Value, String> {
    let mut defaults = parse_yaml(kind.default_yaml(), Path::new(kind.relative_path()))?;
    if value.is_object() {
        deep_merge(&mut defaults, value);
    }
    Ok(defaults)
}

fn normalize_index(mut value: Value) -> Value {
    let Some(index) = value.as_object_mut() else {
        return Value::Object(
            [("items".to_string(), Value::Array(Vec::new()))]
                .into_iter()
                .collect(),
        );
    };
    if !matches!(index.get("items"), Some(Value::Array(_))) {
        index.insert("items".into(), Value::Array(Vec::new()));
    }
    value
}

fn merge_app(mut current: Value, mut patch: Value) -> Result<Value, String> {
    let nameserver_policy = patch
        .as_object_mut()
        .expect("patch object was validated")
        .remove("nameserverPolicy")
        .map(empty_object_for_null);
    deep_merge(&mut current, patch);
    if let Some(nameserver_policy) = nameserver_policy {
        current
            .as_object_mut()
            .ok_or_else(|| "stored configuration must be a JSON object".to_string())?
            .insert("nameserverPolicy".into(), nameserver_policy);
    }
    Ok(current)
}

fn merge_mihomo(mut current: Value, mut patch: Value) -> Result<Value, String> {
    let nameserver_policy = patch
        .as_object_mut()
        .expect("patch object was validated")
        .get_mut("dns")
        .and_then(Value::as_object_mut)
        .and_then(|dns| dns.remove("nameserver-policy"))
        .map(empty_object_for_null);
    deep_merge(&mut current, patch);
    if let Some(nameserver_policy) = nameserver_policy {
        current
            .as_object_mut()
            .and_then(|root| root.get_mut("dns"))
            .and_then(Value::as_object_mut)
            .ok_or_else(|| "stored dns configuration must be a JSON object".to_string())?
            .insert("nameserver-policy".into(), nameserver_policy);
    }
    Ok(current)
}

fn empty_object_for_null(value: Value) -> Value {
    if value.is_null() {
        Value::Object(Default::default())
    } else {
        value
    }
}

fn remove_non_numeric_mihomo_ports(patch: &mut Value) {
    const PORT_KEYS: [&str; 5] = [
        "mixed-port",
        "socks-port",
        "port",
        "redir-port",
        "tproxy-port",
    ];

    let Some(patch) = patch.as_object_mut() else {
        return;
    };
    for key in PORT_KEYS {
        if patch.get(key).is_some_and(|value| !value.is_number()) {
            patch.remove(key);
        }
    }
}

fn deep_merge(target: &mut Value, patch: Value) {
    let Value::Object(patch) = patch else {
        *target = patch;
        return;
    };
    let Some(target) = target.as_object_mut() else {
        return;
    };

    for (key, patch_value) in patch {
        match patch_value {
            Value::Object(patch_value) => merge_object_entry(target, key, patch_value),
            Value::Array(patch_value) => {
                target.insert(trim_wrap(&key).to_string(), Value::Array(patch_value));
            }
            patch_value => {
                // Electron only normalizes wrapper keys for object and array values.
                target.insert(key, patch_value);
            }
        }
    }
}

fn merge_object_entry(
    target: &mut serde_json::Map<String, Value>,
    key: String,
    patch_value: serde_json::Map<String, Value>,
) {
    if let Some(key) = key.strip_suffix('!') {
        target.insert(trim_wrap(key).to_string(), Value::Object(patch_value));
        return;
    }

    let key = trim_wrap(&key).to_string();
    let target_value = target
        .entry(key)
        .or_insert_with(|| Value::Object(Default::default()));
    if is_javascript_falsy(target_value) {
        *target_value = Value::Object(Default::default());
    }
    if target_value.is_object() {
        deep_merge(target_value, Value::Object(patch_value));
    }
}

fn trim_wrap(key: &str) -> &str {
    key.strip_prefix('<')
        .and_then(|key| key.strip_suffix('>'))
        .unwrap_or(key)
}

fn is_javascript_falsy(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Bool(value) => !value,
        Value::Number(value) => value.as_f64().is_some_and(|value| value == 0.0),
        Value::String(value) => value.is_empty(),
        Value::Array(_) | Value::Object(_) => false,
    }
}

fn create_temporary_file(destination: &Path) -> Result<(PathBuf, File), String> {
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMPORARY_SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let file_name = destination
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("invalid configuration filename: {}", destination.display()))?;

    for _ in 0..64 {
        let sequence = TEMPORARY_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let temporary = destination.with_file_name(format!(
            ".{file_name}.{}.{}.tmp",
            std::process::id(),
            sequence
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
        {
            Ok(file) => return Ok((temporary, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(format!("failed to create {}: {error}", temporary.display()));
            }
        }
    }

    Err(format!(
        "failed to allocate a unique temporary file next to {}",
        destination.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::{
        deep_merge, public_mihomo_config, reject_public_mihomo_secret, ConfigKind, ConfigState,
        ConfigStore,
    };
    use serde_json::json;
    use std::sync::{Arc, Barrier};

    #[test]
    fn initializes_missing_config_from_its_default() {
        let directory = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(directory.path().to_path_buf());

        let config = store.get(ConfigKind::App).unwrap();

        assert_eq!(config["core"], "mihomo");
        assert!(directory.path().join("config/app.yaml").is_file());
    }

    #[test]
    fn initializes_macos_mihomo_and_index_defaults_without_losing_yaml_keys() {
        let directory = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(directory.path().to_path_buf());

        let mihomo = store.get(ConfigKind::Mihomo).unwrap();
        let profiles = store.get(ConfigKind::ProfileIndex).unwrap();
        let overrides = store.get(ConfigKind::OverrideIndex).unwrap();

        assert_eq!(mihomo["mixed-port"], 7890);
        assert_eq!(mihomo["tun"]["device"], "utun1500");
        assert!(mihomo["dns"]["nameserver-policy"].is_null());
        assert_eq!(profiles, json!({ "items": [] }));
        assert_eq!(overrides, json!({ "items": [] }));
    }

    #[test]
    fn public_mihomo_configuration_never_exposes_the_controller_secret() {
        let config = public_mihomo_config(json!({
            "secret": "controller-secret",
            "mixed-port": 7890
        }));

        assert!(config.get("secret").is_none());
        assert_eq!(config["mixed-port"], 7890);
        assert!(reject_public_mihomo_secret(&json!({ "secret": "new-secret" })).is_err());
        assert!(reject_public_mihomo_secret(&json!({ "mixed-port": 7891 })).is_ok());
    }

    #[test]
    fn invalid_existing_yaml_is_reported_without_being_replaced() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config/app.yaml");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "appTheme: [not valid").unwrap();
        let store = ConfigStore::new(directory.path().to_path_buf());

        assert!(store.get(ConfigKind::App).is_err());
        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            "appTheme: [not valid"
        );
    }

    #[test]
    fn set_does_not_replace_an_invalid_existing_profile_index() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("profiles/index.yaml");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let invalid = "items: [not valid";
        std::fs::write(&path, invalid).unwrap();
        let store = ConfigStore::new(directory.path().to_path_buf());

        assert!(store
            .set(ConfigKind::ProfileIndex, json!({ "items": [] }))
            .is_err());
        assert_eq!(std::fs::read_to_string(path).unwrap(), invalid);
    }

    #[test]
    fn existing_app_config_is_completed_in_memory_without_rewriting_it() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config/app.yaml");
        let contents = "appTheme: dark\n";
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, contents).unwrap();
        let store = ConfigStore::new(directory.path().to_path_buf());

        let config = store.get(ConfigKind::App).unwrap();

        assert_eq!(config["appTheme"], "dark");
        assert_eq!(config["core"], "mihomo");
        assert_eq!(std::fs::read_to_string(path).unwrap(), contents);
    }

    #[test]
    fn existing_mihomo_config_is_completed_in_memory_without_rewriting_it() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config/mihomo.yaml");
        let contents = "mode: direct\n";
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, contents).unwrap();
        let store = ConfigStore::new(directory.path().to_path_buf());

        let config = store.get(ConfigKind::Mihomo).unwrap();

        assert_eq!(config["mode"], "direct");
        assert_eq!(config["mixed-port"], 7890);
        assert_eq!(std::fs::read_to_string(path).unwrap(), contents);
    }

    #[test]
    fn optional_mihomo_read_does_not_initialize_missing_configuration() {
        let directory = tempfile::tempdir().unwrap();
        let state = ConfigState::new(directory.path().to_path_buf());

        assert_eq!(state.controlled_mihomo_config_if_present().unwrap(), None);
        assert!(!directory.path().join("config/mihomo.yaml").exists());
    }

    #[test]
    fn mihomo_revision_advances_only_after_successful_writes() {
        let directory = tempfile::tempdir().unwrap();
        let state = ConfigState::new(directory.path().to_path_buf());
        let (_, initial_revision) = state.controlled_mihomo_config_with_revision().unwrap();
        assert_eq!(initial_revision, 0);

        let (patched, patched_revision) = state
            .patch_controlled_mihomo_config(json!({ "mode": "global" }))
            .unwrap();
        assert_eq!(patched["mode"], "global");
        assert_eq!(patched_revision, 1);

        state.fail_next_atomic_write_for_test();
        assert!(state
            .patch_controlled_mihomo_config(json!({ "mode": "direct" }))
            .is_err());
        let (after_failure, failure_revision) =
            state.controlled_mihomo_config_with_revision().unwrap();
        assert_eq!(after_failure["mode"], "global");
        assert_eq!(failure_revision, 1);
    }

    #[test]
    fn mihomo_patch_and_set_cas_reject_stale_revisions_without_writing() {
        let directory = tempfile::tempdir().unwrap();
        let state = ConfigState::new(directory.path().to_path_buf());
        let (_, revision) = state.controlled_mihomo_config_with_revision().unwrap();

        let (patched, next_revision) = state
            .patch_controlled_mihomo_config_if_revision(
                json!({ "tun": { "enable": true } }),
                revision,
            )
            .unwrap()
            .unwrap();
        assert_eq!(patched["tun"]["enable"], true);
        assert_eq!(next_revision, revision + 1);

        assert!(state
            .patch_controlled_mihomo_config_if_revision(json!({ "mode": "global" }), revision,)
            .unwrap()
            .is_none());
        assert!(state
            .set_controlled_mihomo_config_if_revision(
                json!({ "mode": "direct", "tun": { "enable": false } }),
                revision,
            )
            .unwrap()
            .is_none());
        let (unchanged, unchanged_revision) =
            state.controlled_mihomo_config_with_revision().unwrap();
        assert_eq!(unchanged["tun"]["enable"], true);
        assert_ne!(unchanged["mode"], "global");
        assert_eq!(unchanged_revision, next_revision);

        let (replaced, replaced_revision) = state
            .set_controlled_mihomo_config_if_revision(
                json!({ "mode": "direct", "tun": { "enable": false } }),
                next_revision,
            )
            .unwrap()
            .unwrap();
        assert_eq!(replaced["tun"]["enable"], false);
        assert_eq!(replaced_revision, next_revision + 1);
    }

    #[test]
    fn concurrent_mihomo_cas_allows_exactly_one_writer() {
        let directory = tempfile::tempdir().unwrap();
        let state = Arc::new(ConfigState::new(directory.path().to_path_buf()));
        let (_, revision) = state.controlled_mihomo_config_with_revision().unwrap();
        let barrier = Arc::new(Barrier::new(3));
        let writers = ["rule", "global"].map(|mode| {
            let state = state.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                state
                    .patch_controlled_mihomo_config_if_revision(json!({ "mode": mode }), revision)
                    .unwrap()
            })
        });
        barrier.wait();

        let outcomes = writers.map(|writer| writer.join().unwrap());
        assert_eq!(outcomes.iter().filter(|result| result.is_some()).count(), 1);
        let (stored, final_revision) = state.controlled_mihomo_config_with_revision().unwrap();
        assert!(stored["mode"] == "rule" || stored["mode"] == "global");
        assert_eq!(final_revision, revision + 1);
    }

    #[test]
    fn composite_config_cas_commits_mihomo_and_auto_dns_together() {
        let directory = tempfile::tempdir().unwrap();
        let state = ConfigState::new(directory.path().to_path_buf());
        let (mut candidate, mihomo_revision) =
            state.controlled_mihomo_config_with_revision().unwrap();
        let (_, app_revision) = state.app_config_with_revision().unwrap();
        candidate["mode"] = json!("global");

        let committed = state
            .set_controlled_mihomo_and_auto_dns_if_revisions(
                candidate,
                Some(false),
                mihomo_revision,
                app_revision,
            )
            .unwrap()
            .unwrap();

        assert_eq!(committed.mihomo_config["mode"], "global");
        assert_eq!(committed.mihomo_revision, mihomo_revision + 1);
        assert_eq!(committed.app_config.as_ref().unwrap()["autoSetDNS"], false);
        assert_eq!(committed.app_revision, app_revision + 1);
        assert_eq!(state.controlled_mihomo_config().unwrap()["mode"], "global");
        assert_eq!(state.app_config().unwrap()["autoSetDNS"], false);
    }

    #[test]
    fn composite_config_cas_rejects_either_revision_conflict_without_writing() {
        let directory = tempfile::tempdir().unwrap();
        let state = ConfigState::new(directory.path().to_path_buf());
        let (candidate, initial_mihomo_revision) =
            state.controlled_mihomo_config_with_revision().unwrap();
        let (_, initial_app_revision) = state.app_config_with_revision().unwrap();
        state
            .patch_controlled_mihomo_config(json!({ "mode": "global" }))
            .unwrap();

        let mihomo_path = directory.path().join("config/mihomo.yaml");
        let app_path = directory.path().join("config/app.yaml");
        let before_stale_mihomo = (
            std::fs::read(&mihomo_path).unwrap(),
            std::fs::read(&app_path).unwrap(),
        );
        assert!(state
            .set_controlled_mihomo_and_auto_dns_if_revisions(
                candidate.clone(),
                Some(true),
                initial_mihomo_revision,
                initial_app_revision,
            )
            .unwrap()
            .is_none());
        assert_eq!(std::fs::read(&mihomo_path).unwrap(), before_stale_mihomo.0);
        assert_eq!(std::fs::read(&app_path).unwrap(), before_stale_mihomo.1);

        let (_, current_mihomo_revision) = state.controlled_mihomo_config_with_revision().unwrap();
        state
            .patch_app_config_value(json!({ "appTheme": "dark" }))
            .unwrap();
        let before_stale_app = (
            std::fs::read(&mihomo_path).unwrap(),
            std::fs::read(&app_path).unwrap(),
        );
        assert!(state
            .set_controlled_mihomo_and_auto_dns_if_revisions(
                candidate,
                Some(true),
                current_mihomo_revision,
                initial_app_revision,
            )
            .unwrap()
            .is_none());
        assert_eq!(std::fs::read(&mihomo_path).unwrap(), before_stale_app.0);
        assert_eq!(std::fs::read(&app_path).unwrap(), before_stale_app.1);
    }

    #[test]
    fn composite_config_cas_restores_mihomo_when_app_write_fails() {
        let directory = tempfile::tempdir().unwrap();
        let state = ConfigState::new(directory.path().to_path_buf());
        let (previous_mihomo, mihomo_revision) =
            state.controlled_mihomo_config_with_revision().unwrap();
        let (previous_app, app_revision) = state.app_config_with_revision().unwrap();
        let mut candidate = previous_mihomo.clone();
        candidate["mode"] = json!("global");
        state.fail_atomic_write_attempts_for_test(&[2]);

        let error = state
            .set_controlled_mihomo_and_auto_dns_if_revisions(
                candidate,
                Some(true),
                mihomo_revision,
                app_revision,
            )
            .unwrap_err();

        assert!(!error.uncertain);
        assert!(error
            .message
            .contains("controlled configuration was restored"));
        assert_eq!(
            state.controlled_mihomo_config_with_revision().unwrap(),
            (previous_mihomo, mihomo_revision)
        );
        assert_eq!(
            state.app_config_with_revision().unwrap(),
            (previous_app, app_revision)
        );
    }

    #[test]
    fn composite_config_cas_marks_failed_mihomo_restore_uncertain() {
        let directory = tempfile::tempdir().unwrap();
        let state = ConfigState::new(directory.path().to_path_buf());
        let (mut candidate, mihomo_revision) =
            state.controlled_mihomo_config_with_revision().unwrap();
        let (_, app_revision) = state.app_config_with_revision().unwrap();
        candidate["mode"] = json!("global");
        state.fail_atomic_write_attempts_for_test(&[2, 3]);

        let error = state
            .set_controlled_mihomo_and_auto_dns_if_revisions(
                candidate,
                Some(true),
                mihomo_revision,
                app_revision,
            )
            .unwrap_err();

        assert!(error.uncertain);
        assert!(error.message.contains("failed to restore"));
        let (stored, stored_revision) = state.controlled_mihomo_config_with_revision().unwrap();
        assert_eq!(stored["mode"], "global");
        assert_eq!(stored_revision, mihomo_revision);
        assert_eq!(state.app_config_with_revision().unwrap().1, app_revision);
    }

    #[test]
    fn composite_config_cas_without_auto_dns_only_writes_mihomo() {
        let directory = tempfile::tempdir().unwrap();
        let state = ConfigState::new(directory.path().to_path_buf());
        let (mut candidate, mihomo_revision) =
            state.controlled_mihomo_config_with_revision().unwrap();
        let (_, stale_app_revision) = state.app_config_with_revision().unwrap();
        state
            .patch_app_config_value(json!({ "appTheme": "dark" }))
            .unwrap();
        let (previous_app, current_app_revision) = state.app_config_with_revision().unwrap();
        let app_bytes = std::fs::read(directory.path().join("config/app.yaml")).unwrap();
        candidate["mode"] = json!("direct");

        let committed = state
            .set_controlled_mihomo_and_auto_dns_if_revisions(
                candidate,
                None,
                mihomo_revision,
                stale_app_revision,
            )
            .unwrap()
            .unwrap();

        assert_eq!(committed.mihomo_config["mode"], "direct");
        assert_eq!(committed.mihomo_revision, mihomo_revision + 1);
        assert_eq!(committed.app_config, None);
        assert_eq!(committed.app_revision, current_app_revision);
        assert_eq!(
            state.app_config_with_revision().unwrap(),
            (previous_app, current_app_revision)
        );
        assert_eq!(
            std::fs::read(directory.path().join("config/app.yaml")).unwrap(),
            app_bytes
        );
    }

    #[test]
    fn existing_index_with_non_array_items_is_normalized_in_memory_without_rewriting_it() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("profiles/index.yaml");
        let contents = "items: invalid\n";
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, contents).unwrap();
        let store = ConfigStore::new(directory.path().to_path_buf());

        let config = store.get(ConfigKind::ProfileIndex).unwrap();

        assert_eq!(config["items"], json!([]));
        assert_eq!(std::fs::read_to_string(path).unwrap(), contents);
    }

    #[test]
    fn app_patch_deep_merges_except_nameserver_policy() {
        let directory = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(directory.path().to_path_buf());
        store
            .set(
                ConfigKind::App,
                json!({
                    "sysProxy": { "enable": false, "mode": "manual" },
                    "nameserverPolicy": { "old.example": "old" }
                }),
            )
            .unwrap();

        let config = store
            .patch(
                ConfigKind::App,
                json!({
                    "sysProxy": { "enable": true },
                    "nameserverPolicy": { "new.example": "new" }
                }),
            )
            .unwrap();

        assert_eq!(
            config["sysProxy"],
            json!({ "enable": true, "mode": "manual" })
        );
        assert_eq!(config["nameserverPolicy"], json!({ "new.example": "new" }));
    }

    #[test]
    fn null_app_nameserver_policy_is_replaced_with_an_empty_object() {
        let directory = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(directory.path().to_path_buf());
        store
            .patch(
                ConfigKind::App,
                json!({ "nameserverPolicy": { "old.example": "old" } }),
            )
            .unwrap();

        let config = store
            .patch(ConfigKind::App, json!({ "nameserverPolicy": null }))
            .unwrap();

        assert_eq!(config["nameserverPolicy"], json!({}));
    }

    #[test]
    fn patch_rejects_non_object_without_modifying_the_stored_config() {
        let directory = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(directory.path().to_path_buf());
        let original = json!({ "sysProxy": { "enable": false } });
        store.set(ConfigKind::App, original.clone()).unwrap();

        assert!(store.patch(ConfigKind::App, json!(["invalid"])).is_err());
        assert_eq!(
            store.get(ConfigKind::App).unwrap()["sysProxy"]["enable"],
            false
        );
    }

    #[test]
    fn mihomo_patch_deep_merges_except_dns_nameserver_policy() {
        let directory = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(directory.path().to_path_buf());
        store
            .set(
                ConfigKind::Mihomo,
                json!({
                    "dns": {
                        "enable": true,
                        "nameserver-policy": { "old.example": ["https://old.example/dns-query"] }
                    }
                }),
            )
            .unwrap();

        let config = store
            .patch(
                ConfigKind::Mihomo,
                json!({
                    "dns": {
                        "ipv6": false,
                        "nameserver-policy": { "new.example": ["https://new.example/dns-query"] }
                    }
                }),
            )
            .unwrap();

        assert_eq!(config["dns"]["enable"], true);
        assert_eq!(config["dns"]["ipv6"], false);
        assert_eq!(
            config["dns"]["nameserver-policy"],
            json!({ "new.example": ["https://new.example/dns-query"] })
        );
    }

    #[test]
    fn null_mihomo_dns_nameserver_policy_is_replaced_with_an_empty_object() {
        let directory = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(directory.path().to_path_buf());
        store
            .patch(
                ConfigKind::Mihomo,
                json!({ "dns": { "nameserver-policy": { "old.example": ["https://old.example"] } } }),
            )
            .unwrap();

        let config = store
            .patch(
                ConfigKind::Mihomo,
                json!({ "dns": { "nameserver-policy": null } }),
            )
            .unwrap();

        assert_eq!(config["dns"]["nameserver-policy"], json!({}));
    }

    #[test]
    fn mihomo_patch_ignores_non_numeric_port_values() {
        let directory = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(directory.path().to_path_buf());
        store.get(ConfigKind::Mihomo).unwrap();

        let config = store
            .patch(
                ConfigKind::Mihomo,
                json!({
                    "mixed-port": null,
                    "socks-port": "7891",
                    "port": true,
                    "redir-port": false,
                    "tproxy-port": "0"
                }),
            )
            .unwrap();

        assert_eq!(config["mixed-port"], 7890);
        assert_eq!(config["socks-port"], 7891);
        assert_eq!(config["port"], 7892);
        assert_eq!(config["redir-port"], 0);
        assert_eq!(config["tproxy-port"], 0);
        assert!(
            !std::fs::read_to_string(directory.path().join("config/mihomo.yaml"))
                .unwrap()
                .contains("mixed-port: null")
        );
    }

    #[test]
    fn config_state_serializes_mutation_commands() {
        let directory = tempfile::tempdir().unwrap();
        let state = ConfigState::new(directory.path().to_path_buf());

        let lock = state.lock_mutations().unwrap();
        assert!(state.command_lock.try_lock().is_err());
        drop(lock);
        assert!(state.lock_mutations().is_ok());
    }

    #[test]
    fn late_startup_clear_does_not_overwrite_newer_successful_apply() {
        let directory = tempfile::tempdir().unwrap();
        let state = ConfigState::new(directory.path().to_path_buf());
        let (_, startup_revision) = state.app_config_with_revision().unwrap();
        state
            .patch_app_config_value(json!({ "sysProxy": { "enable": true } }))
            .unwrap();

        let cleared = state
            .patch_app_config_if_revision(
                json!({ "sysProxy": { "enable": false } }),
                startup_revision,
            )
            .unwrap();

        assert!(cleared.is_none());
        assert_eq!(state.app_config().unwrap()["sysProxy"]["enable"], true);
    }

    #[test]
    fn uncontended_startup_clear_updates_the_snapshotted_revision() {
        let directory = tempfile::tempdir().unwrap();
        let state = ConfigState::new(directory.path().to_path_buf());
        state
            .patch_app_config_value(json!({ "sysProxy": { "enable": true } }))
            .unwrap();
        let (_, startup_revision) = state.app_config_with_revision().unwrap();

        let cleared = state
            .patch_app_config_if_revision(
                json!({ "sysProxy": { "enable": false } }),
                startup_revision,
            )
            .unwrap()
            .unwrap();

        assert_eq!(cleared["sysProxy"]["enable"], false);
        assert_eq!(state.app_config().unwrap()["sysProxy"]["enable"], false);
    }

    #[test]
    fn object_bang_key_replaces_default_app_object_without_leaking_the_marker() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config/app.yaml");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "sysProxy!:\n  enable: true\n").unwrap();
        let store = ConfigStore::new(directory.path().to_path_buf());

        let config = store.get(ConfigKind::App).unwrap();

        assert_eq!(config["sysProxy"], json!({ "enable": true }));
        assert!(config.get("sysProxy!").is_none());
    }

    #[test]
    fn wrapped_object_patch_key_merges_into_mihomo_key_without_leaking_the_wrapper() {
        let directory = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(directory.path().to_path_buf());

        let config = store
            .patch(ConfigKind::Mihomo, json!({ "<dns>": { "enable": false } }))
            .unwrap();

        assert_eq!(config["dns"]["enable"], false);
        assert_eq!(
            config["dns"]["nameserver"],
            json!([
                "https://doh.pub/dns-query",
                "https://dns.alidns.com/dns-query"
            ])
        );
        assert!(config.get("<dns>").is_none());
    }

    #[test]
    fn scalar_wrapped_merge_keys_remain_literal_like_electron() {
        let mut target = json!({ "key": "original" });
        deep_merge(&mut target, json!({ "<key>": false }));

        assert_eq!(target["key"], "original");
        assert_eq!(target["<key>"], false);
    }

    #[test]
    fn non_object_yaml_roots_return_safe_defaults_without_rewriting_source() {
        const ROOTS: [&str; 3] = ["- item\n", "null\n", "scalar\n"];
        const KINDS: [ConfigKind; 4] = [
            ConfigKind::App,
            ConfigKind::Mihomo,
            ConfigKind::ProfileIndex,
            ConfigKind::OverrideIndex,
        ];

        let directory = tempfile::tempdir().unwrap();
        for (root_index, contents) in ROOTS.into_iter().enumerate() {
            for kind in KINDS {
                let root = directory.path().join(format!(
                    "root-{root_index}-{}",
                    kind.relative_path().replace('/', "-")
                ));
                let path = root.join(kind.relative_path());
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, contents).unwrap();
                let store = ConfigStore::new(root);

                let config = store.get(kind).unwrap();

                assert!(config.is_object());
                match kind {
                    ConfigKind::App => assert_eq!(config["core"], "mihomo"),
                    ConfigKind::Mihomo => assert_eq!(config["mixed-port"], 7890),
                    ConfigKind::ProfileIndex | ConfigKind::OverrideIndex => {
                        assert_eq!(config["items"], json!([]))
                    }
                }
                assert_eq!(std::fs::read_to_string(path).unwrap(), contents);
            }
        }
    }

    #[test]
    fn failed_atomic_write_leaves_existing_file_unchanged() {
        let directory = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(directory.path().to_path_buf());
        let original = json!({ "items": ["original"] });
        store
            .set(ConfigKind::ProfileIndex, original.clone())
            .unwrap();
        store.fail_next_atomic_write_for_test();

        assert!(store
            .set(
                ConfigKind::ProfileIndex,
                json!({ "items": ["replacement"] })
            )
            .is_err());
        assert_eq!(store.get(ConfigKind::ProfileIndex).unwrap(), original);
    }
}
