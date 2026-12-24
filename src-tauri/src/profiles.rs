pub(crate) mod backup;
mod overrides;
mod subscription;
#[cfg(all(test, windows))]
mod windows_tests;
use crate::{
    config::{merge_mihomo_values, ConfigState},
    core::CoreState,
};
use serde_json::{Map, Value};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};
use tauri::{AppHandle, Emitter, State};
use tokio::sync::Mutex;

const PROFILE_ID_MAX_LENGTH: usize = 128;
static PROFILE_ID_SEQUENCE: AtomicU64 = AtomicU64::new(0);
static PROFILE_WRITE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
struct TestPause {
    reached: std::sync::Arc<tokio::sync::Barrier>,
    resume: std::sync::Arc<tokio::sync::Notify>,
}

pub struct ProfileState {
    root: PathBuf,
    mutation_lock: Mutex<()>,
    #[cfg(windows)]
    pub(crate) windows_recovered: std::sync::atomic::AtomicBool,
    #[cfg(windows)]
    pub(crate) windows_tun: std::sync::Mutex<Option<crate::windows::tun::Session>>,
    #[cfg(test)]
    lifecycle_pause: Mutex<Option<TestPause>>,
    #[cfg(test)]
    switch_pause: Mutex<Option<TestPause>>,
    #[cfg(test)]
    fail_next_profile_publish: std::sync::atomic::AtomicBool,
}

impl ProfileState {
    #[cfg(windows)]
    pub(crate) fn windows_tun_path(&self) -> PathBuf {
        self.root.join("windows-tun.json")
    }

    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            mutation_lock: Mutex::new(()),
            #[cfg(windows)]
            windows_recovered: std::sync::atomic::AtomicBool::new(false),
            #[cfg(windows)]
            windows_tun: std::sync::Mutex::new(None),
            #[cfg(test)]
            lifecycle_pause: Mutex::new(None),
            #[cfg(test)]
            switch_pause: Mutex::new(None),
            #[cfg(test)]
            fail_next_profile_publish: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn profile_path(&self, id: &str) -> Result<PathBuf, String> {
        validate_profile_id(id)?;
        let profiles = self.root.join("profiles");
        if let Ok(metadata) = fs::symlink_metadata(&profiles) {
            if metadata.file_type().is_symlink() {
                return Err("profile directory must not be a symbolic link".into());
            }
        }
        let path = profiles.join(format!("{id}.yaml"));
        if let Ok(metadata) = fs::symlink_metadata(&path) {
            if metadata.file_type().is_symlink() {
                return Err("profile file must not be a symbolic link".into());
            }
            if !metadata.file_type().is_file() {
                return Err("profile path must be a regular file".into());
            }
        }
        Ok(path)
    }

    fn read_profile(&self, id: &str) -> Result<String, String> {
        let path = self.profile_path(id)?;
        let contents = fs::read_to_string(&path)
            .map_err(|error| format!("failed to read profile {id}: {error}"))?;
        serialize_profile_yaml(parse_profile_yaml(&contents, id)?, id)
    }

    fn write_profile(&self, id: &str, content: &str) -> Result<(), String> {
        let contents = serialize_profile_yaml(parse_profile_yaml(content, id)?, id)?;
        let path = self.profile_path(id)?;
        atomic_write(&path, contents.as_bytes())
    }

    fn transaction_path(&self) -> PathBuf {
        self.root.join(".profile-transaction.yaml")
    }

    fn write_transaction(&self, transaction: &Value) -> Result<(), String> {
        atomic_write(
            &self.transaction_path(),
            serde_yaml::to_string(transaction)
                .map_err(|error| format!("failed to serialize profile transaction: {error}"))?
                .as_bytes(),
        )
    }

    fn clear_transaction(&self) -> Result<(), String> {
        match fs::remove_file(self.transaction_path()) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!(
                "failed to clear pending profile transaction: {error}"
            )),
        }
    }

    // A transaction is intentionally completed toward the new profile after a process crash.
    // The canonical runtime may already be new, and this makes the index/profile converge before
    // the next lifecycle operation starts a core from it.
    pub(crate) fn recover_pending_transaction(&self, config: &ConfigState) -> Result<(), String> {
        let path = self.transaction_path();
        let contents = match fs::read_to_string(&path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(format!(
                    "failed to read pending profile transaction: {error}"
                ))
            }
        };
        let transaction: Value = serde_yaml::from_str(&contents)
            .map_err(|error| format!("failed to parse pending profile transaction: {error}"))?;
        let kind = transaction.get("kind").and_then(Value::as_str);
        match kind {
            Some("selection") => {
                let next_index = transaction
                    .get("next_index")
                    .cloned()
                    .ok_or_else(|| "pending profile selection has no next index".to_string())?;
                validate_profile_index(&next_index)?;
                Self::update_index(config, next_index)?;
            }
            Some("edit") => {
                let id = transaction
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "pending profile edit has no profile id".to_string())?;
                validate_profile_id(id)?;
                let staged_name = transaction
                    .get("staged")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "pending profile edit has no staged file".to_string())?;
                if staged_name.contains('/') || staged_name.contains('\\') {
                    return Err("pending profile edit has an invalid staged file".into());
                }
                let destination = self.profile_path(id)?;
                let staged = destination.with_file_name(staged_name);
                match fs::symlink_metadata(&staged) {
                    Ok(metadata) => {
                        if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
                            return Err(
                                "pending profile edit staged file must be a regular file".into()
                            );
                        }
                        fs::rename(&staged, &destination).map_err(|error| {
                            format!("failed to recover pending profile edit: {error}")
                        })?;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        let expected = transaction
                            .get("content")
                            .and_then(Value::as_str)
                            .ok_or_else(|| {
                                "pending published profile edit has no expected content".to_string()
                            })?;
                        let actual = self.read_profile(id)?;
                        if actual != expected {
                            return Err(
                                "pending profile edit was published but its destination does not match the journal"
                                    .into(),
                            );
                        }
                    }
                    Err(error) => {
                        return Err(format!("failed to inspect pending profile edit: {error}"))
                    }
                }
            }
            Some("add") => self.recover_pending_profile_add(&transaction, config)?,
            Some("remove") => self.recover_pending_profile_remove(&transaction, config)?,
            Some("add-rollback") => {
                self.recover_pending_profile_add_rollback(&transaction, config)?
            }
            Some("remove-rollback") => {
                self.recover_pending_profile_remove_rollback(&transaction, config)?
            }
            _ => return Err("pending profile transaction has an unknown kind".into()),
        }
        self.clear_transaction()
    }

    fn recover_pending_profile_add(
        &self,
        transaction: &Value,
        config: &ConfigState,
    ) -> Result<(), String> {
        let (old_index, next_index, id) = transaction_profile_indexes(transaction, "add")?;
        ensure_profile_absent(&old_index, &id)?;
        ensure_profile_exists(&next_index, &id)?;
        ensure_unchanged_profile_selection(&old_index, &next_index, "add")?;
        let expected = transaction
            .get("content")
            .and_then(Value::as_str)
            .ok_or_else(|| "pending profile add has no expected content".to_string())?;
        let destination = self.profile_path(&id)?;
        let staged = self.transaction_staged_path(transaction, &destination, &id, ".candidate")?;

        match (
            regular_file_exists(&destination)?,
            regular_file_exists(&staged)?,
        ) {
            (false, true) => self.publish_staged_profile(&staged, &destination)?,
            (true, false) => {}
            (true, true) => {
                return Err("pending profile add has both staged and published files".into())
            }
            (false, false) => {
                return Err("pending profile add has no staged or published file".into())
            }
        }
        if self.read_profile(&id)? != expected {
            return Err("pending profile add destination does not match the journal".into());
        }
        Self::update_index(config, next_index)?;
        Ok(())
    }

    fn recover_pending_profile_remove(
        &self,
        transaction: &Value,
        config: &ConfigState,
    ) -> Result<(), String> {
        let (old_index, next_index, id) = transaction_profile_indexes(transaction, "remove")?;
        ensure_profile_exists(&old_index, &id)?;
        ensure_profile_absent(&next_index, &id)?;
        ensure_unchanged_profile_selection(&old_index, &next_index, "remove")?;
        let destination = self.profile_path(&id)?;
        let staged = self.transaction_staged_path(transaction, &destination, &id, ".removed")?;

        match (
            regular_file_exists(&destination)?,
            regular_file_exists(&staged)?,
        ) {
            (true, false) => fs::rename(&destination, &staged)
                .map_err(|error| format!("failed to recover pending profile removal: {error}"))?,
            (false, true) | (false, false) => {}
            (true, true) => {
                return Err("pending profile removal has both live and staged files".into())
            }
        }
        Self::update_index(config, next_index)?;
        if regular_file_exists(&staged)? {
            fs::remove_file(&staged)
                .map_err(|error| format!("failed to finalize pending profile removal: {error}"))?;
        }
        Ok(())
    }

    fn recover_pending_profile_add_rollback(
        &self,
        transaction: &Value,
        config: &ConfigState,
    ) -> Result<(), String> {
        let (old_index, _next_index, id) =
            transaction_profile_indexes(transaction, "add rollback")?;
        if config.profile_index()? != old_index {
            return Err("pending profile add rollback no longer matches the stored index".into());
        }
        let destination = self.profile_path(&id)?;
        let staged = self.transaction_staged_path(transaction, &destination, &id, ".candidate")?;
        for path in [&destination, &staged] {
            if regular_file_exists(path)? {
                fs::remove_file(path)
                    .map_err(|error| format!("failed to recover aborted profile add: {error}"))?;
            }
        }
        Ok(())
    }

    fn recover_pending_profile_remove_rollback(
        &self,
        transaction: &Value,
        config: &ConfigState,
    ) -> Result<(), String> {
        let (old_index, _next_index, id) =
            transaction_profile_indexes(transaction, "remove rollback")?;
        if config.profile_index()? != old_index {
            return Err(
                "pending profile removal rollback no longer matches the stored index".into(),
            );
        }
        let destination = self.profile_path(&id)?;
        let staged = self.transaction_staged_path(transaction, &destination, &id, ".removed")?;
        match (
            regular_file_exists(&destination)?,
            regular_file_exists(&staged)?,
        ) {
            (false, true) => fs::rename(&staged, &destination)
                .map_err(|error| format!("failed to recover aborted profile removal: {error}"))?,
            (true, false) => {}
            (false, false) => {
                return Err("pending profile removal rollback has no profile file".into())
            }
            (true, true) => {
                return Err("pending profile removal rollback has duplicate files".into())
            }
        }
        Ok(())
    }

    fn transaction_staged_path(
        &self,
        transaction: &Value,
        destination: &Path,
        id: &str,
        suffix: &str,
    ) -> Result<PathBuf, String> {
        let staged_name = transaction
            .get("staged")
            .and_then(Value::as_str)
            .ok_or_else(|| "pending profile transaction has no staged file".to_string())?;
        if staged_name.contains('/')
            || staged_name.contains('\\')
            || !staged_name.starts_with(&format!(".{id}."))
            || !staged_name.ends_with(suffix)
        {
            return Err("pending profile transaction has an invalid staged file".into());
        }
        Ok(destination.with_file_name(staged_name))
    }

    fn publish_staged_profile(&self, staged: &Path, destination: &Path) -> Result<(), String> {
        #[cfg(test)]
        if self
            .fail_next_profile_publish
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err("injected profile publish failure".into());
        }
        fs::rename(staged, destination).map_err(|error| {
            format!(
                "failed to publish profile {}: {error}",
                destination.display()
            )
        })
    }

    fn runtime_config(&self, config: &ConfigState, index: &Value) -> Result<Value, String> {
        self.compose(
            index,
            config.controlled_mihomo_config()?,
            &config.app_config()?,
            &config.override_index()?,
        )
    }

    pub(crate) fn compose(
        &self,
        index: &Value,
        controlled: Value,
        app: &Value,
        overrides: &Value,
    ) -> Result<Value, String> {
        let selected = index["current"]
            .as_str()
            .map(|id| profile_item(index, id))
            .transpose()?;
        self.compose_profile(
            selected_profile_yaml(self, index)?,
            selected,
            controlled,
            app,
            overrides,
        )
    }

    fn compose_profile(
        &self,
        mut profile: Value,
        selected: Option<&Value>,
        mut controlled: Value,
        app: &Value,
        overrides: &Value,
    ) -> Result<Value, String> {
        if let Some(base) = self.read_base_yaml_override()? {
            profile = merge_mihomo_values(profile, base)?;
        }
        self.apply_overrides(&mut profile, overrides, selected)?;
        strip_runtime_owned_fields(&mut profile);
        let fields = controlled
            .as_object_mut()
            .ok_or("Mihomo configuration patch must be a JSON object")?;
        if app["controlDns"] == false {
            fields.remove("dns");
            fields.remove("hosts");
        }
        if app["controlSniff"] == false {
            fields.remove("sniffer");
        }
        let mut runtime = merge_mihomo_values(profile, controlled)?;
        if app["controlDns"] == false
            && runtime["dns"]["enable"] != true
            && runtime["tun"].is_object()
        {
            runtime["tun"]["dns-hijack"] = serde_json::json!([]);
        }
        // Imported profiles and overrides cannot opt into a privileged mode.
        #[cfg(windows)]
        {
            crate::windows::tun::apply(
                &mut runtime,
                self.windows_tun
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref(),
            )?;
        }
        Ok(runtime)
    }

    pub(crate) fn selected_runtime_config(&self, config: &ConfigState) -> Result<Value, String> {
        self.runtime_config(config, &config.profile_index()?)
    }

    #[allow(dead_code)] // Consumed by the Task 3 TUN transaction layer.
    pub(crate) fn selected_runtime_config_with_controlled(
        &self,
        config: &ConfigState,
        candidate: Value,
    ) -> Result<Value, String> {
        self.compose(
            &config.profile_index()?,
            candidate,
            &config.app_config()?,
            &config.override_index()?,
        )
    }

    #[allow(dead_code)] // Establishes the Task 3 lock order before its transaction is wired.
    pub(crate) async fn lock_mutations(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.mutation_lock.lock().await
    }

    pub(crate) async fn start_core_with_selected_profile(
        &self,
        config: &ConfigState,
        core: &CoreState,
    ) -> Result<crate::core::CoreSnapshot, String> {
        // Profile selection and core lifecycle share this lock. The runtime snapshot is therefore
        // always started before a concurrent profile switch can update its metadata or runtime.
        let _lock = self.mutation_lock.lock().await;
        self.recover_pending_transaction(config)?;
        let runtime = self.selected_runtime_config(config)?;
        self.pause_lifecycle_after_runtime_if_hooked().await;
        core.start_operation_with_runtime_config(runtime).await
    }

    pub(crate) async fn restart_core_with_selected_profile(
        &self,
        config: &ConfigState,
        core: &CoreState,
    ) -> Result<crate::core::CoreSnapshot, String> {
        let _lock = self.mutation_lock.lock().await;
        self.recover_pending_transaction(config)?;
        let runtime = self.selected_runtime_config(config)?;
        self.pause_lifecycle_after_runtime_if_hooked().await;
        core.restart_operation_with_runtime_config(runtime).await
    }

    fn read_base_yaml_override(&self) -> Result<Option<Value>, String> {
        let path = self.root.join("overrides/base.yaml");
        match fs::read_to_string(&path) {
            Ok(contents) => parse_yaml_object(&contents, &path).map(Some),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(format!(
                "failed to read basic YAML override {}: {error}",
                path.display()
            )),
        }
    }

    fn update_index(config: &ConfigState, index: Value) -> Result<Value, String> {
        validate_profile_index(&index)?;
        config.set_profile_index(index)
    }

    async fn switch_current(
        &self,
        id: &str,
        config: &ConfigState,
        core: &CoreState,
    ) -> Result<Value, String> {
        let _lock = self.mutation_lock.lock().await;
        self.pause_switch_after_lock_if_hooked().await;
        self.recover_pending_transaction(config)?;
        let old_index = config.profile_index()?;
        // Check under the lock: a second selection can have been queued while
        // the first was still starting the core. Metadata changes bypass this.
        #[cfg(windows)]
        if old_index["current"] == id {
            return Ok(old_index);
        }
        let mut next_index = old_index.clone();
        ensure_profile_exists(&next_index, id)?;
        next_index
            .as_object_mut()
            .expect("profile index was validated")
            .insert("current".into(), Value::String(id.to_string()));
        self.activate_profile_selection_locked(old_index, next_index, config, core)
            .await
    }

    async fn activate_profile_selection_locked(
        &self,
        old_index: Value,
        next_index: Value,
        config: &ConfigState,
        core: &CoreState,
    ) -> Result<Value, String> {
        validate_profile_index(&old_index)?;
        validate_profile_index(&next_index)?;
        let app_config = config.app_config()?;
        let running = core.is_running().await?;
        let hot_reload = app_config
            .get("useHotReloadProfile")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let candidate = self.runtime_config(config, &next_index)?;
        if running && !hot_reload {
            let previous_runtime = core.runtime_config()?;
            self.write_transaction(&serde_json::json!({
                "kind": "selection",
                "old_index": old_index,
                "next_index": next_index,
            }))?;
            if let Err(error) = restart_profile(core, candidate, &previous_runtime).await {
                self.clear_transaction()?;
                return Err(error);
            }
            if let Err(error) = Self::update_index(config, next_index.clone()) {
                return match core
                    .restart_operation_with_runtime_config(previous_runtime)
                    .await
                {
                    Ok(_) => {
                        self.clear_transaction()?;
                        Err(error)
                    }
                    Err(rollback_error) => Err(format!(
                        "{error}; the profile selection remains recoverable from its transaction journal because the previous core could not be restored: {rollback_error}"
                    )),
                };
            }
            self.clear_transaction()?;
            return Ok(next_index);
        }

        let staged = core.stage_runtime_config(candidate).await?;
        if let Err(error) = self.write_transaction(&serde_json::json!({
            "kind": "selection",
            "old_index": old_index,
            "next_index": next_index,
        })) {
            core.discard_staged_runtime_config(&staged);
            return Err(error);
        }

        if running {
            let transaction = match core.begin_hot_reload_staged_runtime_config(staged).await {
                Ok(transaction) => transaction,
                Err(crate::core::HotReloadBeginError::Restored(error)) => {
                    self.clear_transaction()?;
                    return Err(error);
                }
                Err(crate::core::HotReloadBeginError::Uncertain(error)) => return Err(error),
            };
            if let Err(error) = Self::update_index(config, next_index.clone()) {
                return match core.rollback_hot_reload_transaction(transaction).await {
                    Ok(()) => match self.clear_transaction() {
                        Ok(()) => Err(error),
                        Err(clear_error) => Err(format!(
                            "{error}; profile runtime was restored but the recovery journal could not be cleared: {clear_error}"
                        )),
                    },
                    Err(rollback_error) => Err(format!(
                        "{error}; the profile selection remains recoverable from its transaction journal because the active runtime could not be rolled back: {rollback_error}"
                    )),
                };
            }
            core.commit_hot_reload_transaction(
                transaction,
                app_config
                    .get("hotReloadProfileAutoCloseConnection")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            )
            .await;
        } else {
            let transaction = core.begin_staged_runtime_config_transaction(staged)?;
            if let Err(error) = Self::update_index(config, next_index.clone()) {
                return match core.rollback_staged_runtime_config_transaction(transaction) {
                    Ok(()) => {
                        self.clear_transaction()?;
                        Err(error)
                    }
                    Err(rollback_error) => Err(format!(
                        "{error}; the profile selection remains recoverable from its transaction journal because the runtime could not be rolled back: {rollback_error}"
                    )),
                };
            }
            core.commit_staged_runtime_config_transaction(transaction);
        }
        self.clear_transaction()?;
        Ok(next_index)
    }

    async fn save_editor_locked(
        &self,
        id: &str,
        content: &str,
        expected: &str,
        config: &ConfigState,
        core: &CoreState,
    ) -> Result<(), String> {
        if self.read_profile(id)? != expected {
            return Err("profileChanged".into());
        }
        self.set_profile_str_locked(id, content, config, core).await
    }

    async fn set_profile_str_locked(
        &self,
        id: &str,
        content: &str,
        config: &ConfigState,
        core: &CoreState,
    ) -> Result<(), String> {
        let index = config.profile_index()?;
        ensure_profile_exists(&index, id)?;
        if index.get("current").and_then(Value::as_str) != Some(id) {
            #[cfg(windows)]
            self.validate_candidate(config, core, content, id, &index)
                .await?;
            return self.write_profile(id, content);
        }

        let profile = parse_profile_yaml(content, id)?;
        let candidate = self.compose_profile(
            profile.clone(),
            Some(profile_item(&index, id)?),
            config.controlled_mihomo_config()?,
            &config.app_config()?,
            &config.override_index()?,
        )?;
        let app_config = config.app_config()?;
        let running = core.is_running().await?;
        let hot_reload = app_config
            .get("useHotReloadProfile")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let previous_runtime = if running && !hot_reload {
            Some(core.runtime_config()?)
        } else {
            None
        };

        let path = self.profile_path(id)?;
        let serialized_profile = serialize_profile_yaml(profile, id)?;
        let staged_profile = self.stage_profile_contents(id, &serialized_profile)?;
        let staged_name = staged_profile
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| "invalid staged profile file name".to_string())?
            .to_string();
        let staged_runtime = if running && !hot_reload {
            None
        } else {
            match core.stage_runtime_config(candidate.clone()).await {
                Ok(staged) => Some(staged),
                Err(error) => {
                    self.discard_staged_profile(&staged_profile);
                    return Err(error);
                }
            }
        };
        if let Err(error) = self.write_transaction(&serde_json::json!({
            "kind": "edit",
            "id": id,
            "staged": staged_name,
            "content": serialized_profile,
            "phase": "staged",
        })) {
            self.discard_staged_profile(&staged_profile);
            if let Some(staged_runtime) = &staged_runtime {
                core.discard_staged_runtime_config(staged_runtime);
            }
            return Err(error);
        }

        if running && !hot_reload {
            let previous = previous_runtime.expect("running restart has a previous runtime");
            if let Err(error) = restart_profile(core, candidate, &previous).await {
                self.discard_staged_profile(&staged_profile);
                self.clear_transaction()?;
                return Err(error);
            }
            if let Err(error) = self.publish_staged_profile(&staged_profile, &path) {
                return match core
                    .restart_operation_with_runtime_config(previous)
                    .await
                {
                    Ok(_) => {
                        self.discard_staged_profile(&staged_profile);
                        self.clear_transaction()?;
                        Err(error)
                    }
                    Err(rollback_error) => Err(format!(
                        "{error}; the active profile edit remains recoverable from its transaction journal because the previous core could not be restored: {rollback_error}"
                    )),
                };
            }
            self.mark_profile_edit_published(id, &staged_name, &serialized_profile);
            self.clear_transaction()?;
            return Ok(());
        }

        if running {
            let transaction = match core
                .begin_hot_reload_staged_runtime_config(
                    staged_runtime.expect("hot reload has a staged runtime configuration"),
                )
                .await
            {
                Ok(transaction) => transaction,
                Err(crate::core::HotReloadBeginError::Restored(error)) => {
                    self.discard_staged_profile(&staged_profile);
                    self.clear_transaction()?;
                    return Err(error);
                }
                Err(crate::core::HotReloadBeginError::Uncertain(error)) => return Err(error),
            };
            if let Err(error) = self.publish_staged_profile(&staged_profile, &path) {
                return match core.rollback_hot_reload_transaction(transaction).await {
                    Ok(()) => {
                        self.discard_staged_profile(&staged_profile);
                        self.clear_transaction()?;
                        Err(error)
                    }
                    Err(rollback_error) => Err(format!(
                        "{error}; the active profile edit remains recoverable from its transaction journal because the runtime could not be rolled back: {rollback_error}"
                    )),
                };
            }
            self.mark_profile_edit_published(id, &staged_name, &serialized_profile);
            core.commit_hot_reload_transaction(
                transaction,
                app_config
                    .get("hotReloadProfileAutoCloseConnection")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            )
            .await;
        } else {
            let transaction = core.begin_staged_runtime_config_transaction(
                staged_runtime.expect("stopped core has a staged runtime configuration"),
            )?;
            if let Err(error) = self.publish_staged_profile(&staged_profile, &path) {
                return match core.rollback_staged_runtime_config_transaction(transaction) {
                    Ok(()) => {
                        self.discard_staged_profile(&staged_profile);
                        self.clear_transaction()?;
                        Err(error)
                    }
                    Err(rollback_error) => Err(format!(
                        "{error}; the active profile edit remains recoverable from its transaction journal because the runtime could not be rolled back: {rollback_error}"
                    )),
                };
            }
            self.mark_profile_edit_published(id, &staged_name, &serialized_profile);
            core.commit_staged_runtime_config_transaction(transaction);
        }
        self.clear_transaction()?;
        Ok(())
    }

    async fn validate_candidate(
        &self,
        config: &ConfigState,
        core: &CoreState,
        content: &str,
        id: &str,
        index: &Value,
    ) -> Result<(), String> {
        let profile = parse_profile_yaml(content, id)?;
        let candidate = core
            .stage_runtime_config(self.compose_profile(
                profile,
                Some(profile_item(index, id)?),
                config.controlled_mihomo_config()?,
                &config.app_config()?,
                &config.override_index()?,
            )?)
            .await?;
        core.discard_staged_runtime_config(&candidate);
        Ok(())
    }

    async fn add_profile_locked(
        &self,
        config: &ConfigState,
        core: &CoreState,
        mut item: Map<String, Value>,
    ) -> Result<Value, String> {
        let kind = item.get("type").and_then(Value::as_str).unwrap_or("local");
        let remote = kind == "remote";
        if !remote && kind != "local" {
            return Err("invalid profile type".into());
        }
        let content = item
            .remove("file")
            .and_then(|value| value.as_str().map(str::to_owned))
            .ok_or_else(|| "profile content is required".to_string())?;
        let id = item
            .remove("id")
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_else(profile_id);
        validate_profile_id(&id)?;

        let old_index = config.profile_index()?;
        ensure_profile_absent(&old_index, &id)?;
        let destination = self.profile_path(&id)?;
        if destination.exists() {
            return Err(format!("profile file {id} already exists"));
        }

        item.insert("id".into(), Value::String(id.clone()));
        item.entry("type").or_insert(Value::String("local".into()));
        let mut next_index = old_index.clone();
        append_profile_item(&mut next_index, Value::Object(item))?;

        let select_new_profile = old_index.get("current").is_none();
        if select_new_profile {
            next_index
                .as_object_mut()
                .expect("profile index was validated")
                .insert("current".into(), Value::String(id.clone()));
        }
        #[cfg(windows)]
        self.check_override_links(profile_item(&next_index, &id)?, config)?;
        if select_new_profile || remote || cfg!(windows) {
            self.validate_candidate(config, core, &content, &id, &next_index)
                .await?;
        }
        let serialized_profile = serialize_profile_yaml(parse_profile_yaml(&content, &id)?, &id)?;
        let staged = self.stage_profile(&id, &content)?;
        let staged_name = staged
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| "invalid staged profile file name".to_string())?
            .to_string();

        if select_new_profile {
            if let Err(error) = self.publish_staged_profile(&staged, &destination) {
                self.discard_staged_profile(&staged);
                return Err(error);
            }
            if let Err(error) = self
                .activate_profile_selection_locked(
                    old_index.clone(),
                    next_index.clone(),
                    config,
                    core,
                )
                .await
            {
                // An uncertain hot reload deliberately leaves the selection journal behind. The
                // published file is the recovery target for that journal, so only remove it once
                // activation has confirmed the old selection and cleared the journal.
                if !self.transaction_path().exists() && config.profile_index()? == old_index {
                    let _ = fs::remove_file(&destination);
                }
                return Err(error);
            }
            return Ok(next_index);
        }

        if let Err(error) = self.write_transaction(&serde_json::json!({
            "kind": "add",
            "id": id,
            "old_index": old_index,
            "next_index": next_index,
            "staged": staged_name,
            "content": serialized_profile,
        })) {
            self.discard_staged_profile(&staged);
            return Err(error);
        }
        if let Err(error) = self.publish_staged_profile(&staged, &destination) {
            self.discard_staged_profile(&staged);
            self.clear_transaction()?;
            return Err(error);
        }
        if let Err(error) = Self::update_index(config, next_index.clone()) {
            let rollback = serde_json::json!({
                "kind": "add-rollback",
                "id": id,
                "old_index": old_index,
                "next_index": next_index,
                "staged": staged_name,
            });
            if let Err(rollback_journal_error) = self.write_transaction(&rollback) {
                return Err(format!(
                    "{error}; the profile add remains recoverable from its transaction journal because rollback could not be recorded: {rollback_journal_error}"
                ));
            }
            if let Err(rollback_error) = fs::remove_file(&destination) {
                return Err(format!(
                    "{error}; the profile add remains recoverable from its rollback journal: {rollback_error}"
                ));
            }
            self.clear_transaction()?;
            return Err(error);
        }
        self.clear_transaction()?;
        Ok(next_index)
    }

    fn stage_profile(&self, id: &str, content: &str) -> Result<PathBuf, String> {
        let contents = serialize_profile_yaml(parse_profile_yaml(content, id)?, id)?;
        self.stage_profile_contents(id, &contents)
    }

    fn stage_profile_contents(&self, id: &str, contents: &str) -> Result<PathBuf, String> {
        let destination = self.profile_path(id)?;
        let staged = destination.with_file_name(format!(
            ".{id}.{}.{}.candidate",
            std::process::id(),
            PROFILE_WRITE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        atomic_write(&staged, contents.as_bytes())?;
        Ok(staged)
    }

    fn staged_profile_removal_path(&self, id: &str) -> Result<PathBuf, String> {
        let destination = self.profile_path(id)?;
        Ok(destination.with_file_name(format!(
            ".{id}.{}.{}.removed",
            std::process::id(),
            PROFILE_WRITE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        )))
    }

    fn mark_profile_edit_published(&self, id: &str, staged: &str, content: &str) {
        if let Err(error) = self.write_transaction(&serde_json::json!({
            "kind": "edit",
            "id": id,
            "staged": staged,
            "content": content,
            "phase": "published",
        })) {
            // The staged journal also records the expected canonical content, so recovery can
            // prove a rename was already published even if this phase checkpoint cannot persist.
            log::warn!("failed to mark profile edit transaction as published: {error}");
        }
    }

    fn discard_staged_profile(&self, staged: &Path) {
        let _ = fs::remove_file(staged);
    }

    async fn pause_switch_after_lock_if_hooked(&self) {
        #[cfg(test)]
        if let Some(pause) = self.switch_pause.lock().await.take() {
            pause.reached.wait().await;
            pause.resume.notified().await;
        }
    }

    async fn pause_lifecycle_after_runtime_if_hooked(&self) {
        #[cfg(test)]
        if let Some(pause) = self.lifecycle_pause.lock().await.take() {
            pause.reached.wait().await;
            pause.resume.notified().await;
        }
    }

    #[cfg(all(test, unix))]
    async fn pause_next_lifecycle_after_runtime_for_test(
        &self,
        reached: std::sync::Arc<tokio::sync::Barrier>,
        resume: std::sync::Arc<tokio::sync::Notify>,
    ) {
        *self.lifecycle_pause.lock().await = Some(TestPause { reached, resume });
    }

    #[cfg(all(test, unix))]
    async fn pause_next_switch_after_lock_for_test(
        &self,
        reached: std::sync::Arc<tokio::sync::Barrier>,
        resume: std::sync::Arc<tokio::sync::Notify>,
    ) {
        *self.switch_pause.lock().await = Some(TestPause { reached, resume });
    }

    #[cfg(all(test, unix))]
    fn fail_next_profile_publish_for_test(&self) {
        self.fail_next_profile_publish
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    async fn reorder_profile_config(
        &self,
        config: &ConfigState,
        next_index: Value,
    ) -> Result<Value, String> {
        let _lock = self.mutation_lock.lock().await;
        self.recover_pending_transaction(config)?;
        let current_index = config.profile_index()?;
        validate_profile_index(&next_index)?;

        if next_index.get("current") != current_index.get("current") {
            return Err("profile selection can only be changed with change_current_profile".into());
        }
        if !is_pure_profile_reorder(&current_index, &next_index) {
            return Err(
                "profile configuration changes must use the add, update, or remove profile commands"
                    .into(),
            );
        }
        Self::update_index(config, next_index)
    }

    fn metadata_candidate(
        &self,
        config: &ConfigState,
        mut item: Map<String, Value>,
    ) -> Result<Value, String> {
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| "profile item id is required".to_string())?
            .to_string();
        let mut index = config.profile_index()?;
        validate_profile_index(&index)?;
        let existing = profile_item(&index, &id)?
            .as_object()
            .ok_or_else(|| "stored profile item must be an object".to_string())?;
        let existing_type = existing
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| "stored profile item requires a type".to_string())?;
        if item.remove("file").is_some() {
            return Err("profile content must be updated with set_profile_str".into());
        }
        if item.get("type").and_then(Value::as_str) != Some(existing_type) {
            return Err("profile id and type cannot be changed".into());
        }

        let items = index
            .get_mut("items")
            .and_then(Value::as_array_mut)
            .ok_or_else(|| "profile index items must be an array".to_string())?;
        let position = items
            .iter()
            .position(|entry| entry.get("id").and_then(Value::as_str) == Some(&id))
            .expect("profile existence was checked");
        items[position] = Value::Object(item);
        #[cfg(windows)]
        self.check_override_links(&items[position], config)?;
        validate_profile_index(&index)?;
        Ok(index)
    }

    fn update_profile_metadata(
        &self,
        config: &ConfigState,
        item: Map<String, Value>,
    ) -> Result<Value, String> {
        Self::update_index(config, self.metadata_candidate(config, item)?)
    }
}

async fn restart_profile(
    core: &CoreState,
    candidate: Value,
    previous: &Value,
) -> Result<(), String> {
    #[cfg(windows)]
    {
        use crate::core::DelayedRestartBeginError;
        // Unlike a plain restart, this also restores the old child when a
        // validated candidate fails during startup (including bridge startup).
        let tx = core
            .begin_delayed_restart_transaction(candidate, previous.clone())
            .await
            .map_err(|error| match error {
                DelayedRestartBeginError::Restored { message, .. } => message,
                DelayedRestartBeginError::Uncertain { message, .. } => {
                    format!("Profile recovery could not be confirmed. {message}")
                }
            })?;
        core.commit_delayed_restart_transaction(tx);
    }
    #[cfg(not(windows))]
    {
        let _ = previous;
        core.restart_operation_with_runtime_config(candidate)
            .await?;
    }
    Ok(())
}

fn transaction_profile_indexes(
    transaction: &Value,
    description: &str,
) -> Result<(Value, Value, String), String> {
    let old_index = transaction
        .get("old_index")
        .cloned()
        .ok_or_else(|| format!("pending profile {description} has no old index"))?;
    let next_index = transaction
        .get("next_index")
        .cloned()
        .ok_or_else(|| format!("pending profile {description} has no next index"))?;
    let id = transaction
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("pending profile {description} has no profile id"))?
        .to_string();
    validate_profile_id(&id)?;
    validate_profile_index(&old_index)?;
    validate_profile_index(&next_index)?;
    Ok((old_index, next_index, id))
}

fn ensure_unchanged_profile_selection(
    old_index: &Value,
    next_index: &Value,
    description: &str,
) -> Result<(), String> {
    if old_index.get("current") != next_index.get("current") {
        return Err(format!(
            "pending profile {description} must not change the selected profile"
        ));
    }
    Ok(())
}

fn regular_file_exists(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => Ok(true),
        Ok(metadata) if metadata.file_type().is_symlink() => Err(format!(
            "profile transaction path must not be a symbolic link: {}",
            path.display()
        )),
        Ok(_) => Err(format!(
            "profile transaction path must be a regular file: {}",
            path.display()
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!(
            "failed to inspect profile transaction path {}: {error}",
            path.display()
        )),
    }
}

fn validate_profile_id(id: &str) -> Result<(), String> {
    if id.is_empty()
        || id.len() > PROFILE_ID_MAX_LENGTH
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    {
        return Err("profile id must use 1-128 ASCII letters, numbers, '_' or '-'".into());
    }
    Ok(())
}

fn profile_id() -> String {
    format!(
        "profile-{:x}-{:x}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
        PROFILE_ID_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    )
}

fn parse_yaml_object(contents: &str, path: &Path) -> Result<Value, String> {
    let value: Value = serde_yaml::from_str(contents)
        .map_err(|error| format!("failed to parse {}: {error}", path.display()))?;
    value
        .is_object()
        .then_some(value)
        .ok_or_else(|| format!("{} must contain a YAML object", path.display()))
}

fn parse_profile_yaml(contents: &str, id: &str) -> Result<Value, String> {
    let mut value = parse_yaml_object(contents, Path::new(id))?;
    strip_runtime_owned_fields(&mut value);
    Ok(value)
}

fn serialize_profile_yaml(value: Value, id: &str) -> Result<String, String> {
    serde_yaml::to_string(&value)
        .map_err(|error| format!("failed to serialize profile {id}: {error}"))
}

fn selected_profile_yaml(state: &ProfileState, index: &Value) -> Result<Value, String> {
    let Some(id) = index.get("current").and_then(Value::as_str) else {
        return Ok(Value::Object(Map::new()));
    };
    profile_item(index, id)?;
    parse_profile_yaml(&state.read_profile(id)?, id)
}

fn profile_item<'a>(index: &'a Value, id: &str) -> Result<&'a Value, String> {
    index
        .get("items")
        .and_then(Value::as_array)
        .and_then(|items| {
            items
                .iter()
                .find(|item| item.get("id").and_then(Value::as_str) == Some(id))
        })
        .ok_or_else(|| format!("profile {id} does not exist"))
}

fn ensure_profile_exists(index: &Value, id: &str) -> Result<(), String> {
    validate_profile_id(id)?;
    profile_item(index, id).map(|_| ())
}

fn ensure_profile_absent(index: &Value, id: &str) -> Result<(), String> {
    validate_profile_id(id)?;
    if profile_item(index, id).is_ok() {
        return Err(format!("profile {id} already exists"));
    }
    Ok(())
}

fn is_pure_profile_reorder(current: &Value, next: &Value) -> bool {
    let Some(current_items) = current.get("items").and_then(Value::as_array) else {
        return false;
    };
    let Some(next_items) = next.get("items").and_then(Value::as_array) else {
        return false;
    };
    if current_items.len() != next_items.len() {
        return false;
    }

    let mut current_by_id = std::collections::BTreeMap::new();
    for item in current_items {
        let Some(id) = item.get("id").and_then(Value::as_str) else {
            return false;
        };
        if current_by_id.insert(id, item).is_some() {
            return false;
        }
    }
    next_items.iter().all(|item| {
        item.get("id")
            .and_then(Value::as_str)
            .and_then(|id| current_by_id.get(id))
            == Some(&item)
    })
}

fn append_profile_item(index: &mut Value, item: Value) -> Result<(), String> {
    let id = item
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| "profile item id is required".to_string())?;
    let items = index
        .get_mut("items")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| "profile index items must be an array".to_string())?;
    if items
        .iter()
        .any(|entry| entry.get("id").and_then(Value::as_str) == Some(id))
    {
        return Err(format!("profile {id} already exists"));
    }
    items.push(item);
    Ok(())
}

fn validate_profile_index(index: &Value) -> Result<(), String> {
    let items = index
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| "profile index items must be an array".to_string())?;
    let mut ids = std::collections::BTreeSet::new();
    for item in items {
        let item = item
            .as_object()
            .ok_or_else(|| "profile index item must be an object".to_string())?;
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| "profile index item requires an id".to_string())?;
        validate_profile_id(id)?;
        if !ids.insert(id) {
            return Err(format!("profile index contains duplicate id {id}"));
        }
        if !matches!(
            item.get("type").and_then(Value::as_str),
            Some("local" | "remote")
        ) {
            return Err("profile index item type must be local or remote".into());
        }
    }
    if let Some(current) = index.get("current").and_then(Value::as_str) {
        ensure_profile_exists(index, current)?;
    }
    Ok(())
}

fn strip_runtime_owned_fields(value: &mut Value) {
    let Some(value) = value.as_object_mut() else {
        return;
    };
    for key in [
        "external-controller",
        "external-controller-pipe",
        "external-controller-tls",
        "external-controller-unix",
        "secret",
        "external-ui",
        "external-ui-name",
        "external-ui-url",
    ] {
        value.remove(key);
    }
}

pub(crate) fn atomic_write(destination: &Path, contents: &[u8]) -> Result<(), String> {
    let parent = destination
        .parent()
        .ok_or_else(|| format!("profile path has no parent: {}", destination.display()))?;
    fs::create_dir_all(parent).map_err(|error| {
        format!(
            "failed to create profile directory {}: {error}",
            parent.display()
        )
    })?;
    let temporary = destination.with_file_name(format!(
        ".{}.{}.{}.tmp",
        destination
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("profile"),
        std::process::id(),
        PROFILE_WRITE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        let mut options = OpenOptions::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .create_new(true)
            .write(true)
            .open(&temporary)
            .map_err(|error| format!("failed to create {}: {error}", temporary.display()))?;
        file.write_all(contents)
            .map_err(|error| format!("failed to write {}: {error}", temporary.display()))?;
        file.sync_all()
            .map_err(|error| format!("failed to sync {}: {error}", temporary.display()))?;
        fs::rename(&temporary, destination).map_err(|error| {
            format!(
                "failed to replace profile {}: {error}",
                destination.display()
            )
        })
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

#[tauri::command]
pub fn get_profile_item(config: State<'_, ConfigState>, id: String) -> Result<Value, String> {
    let index = config.profile_index()?;
    profile_item(&index, &id).cloned()
}

#[tauri::command]
pub fn get_current_profile_item(config: State<'_, ConfigState>) -> Result<Value, String> {
    let index = config.profile_index()?;
    let id = index
        .get("current")
        .and_then(Value::as_str)
        .ok_or_else(|| "no profile is currently selected".to_string())?;
    profile_item(&index, id).cloned()
}

#[tauri::command]
pub fn get_profile_str(state: State<'_, ProfileState>, id: String) -> Result<String, String> {
    state.read_profile(&id)
}

#[tauri::command]
pub async fn set_profile_str(
    state: State<'_, ProfileState>,
    config: State<'_, ConfigState>,
    core: State<'_, CoreState>,
    id: String,
    content: String,
    expected: String,
) -> Result<(), String> {
    let _lock = state.mutation_lock.lock().await;
    state.recover_pending_transaction(&config)?;
    state
        .save_editor_locked(&id, &content, &expected, &config, &core)
        .await
}

// The WebView2 file input can silently ignore a programmatic click. Keep
// selection and reading together so the webview cannot supply a file path.
#[cfg(windows)]
#[tauri::command]
pub async fn pick_profile_file(window: tauri::WebviewWindow) -> Result<Option<Value>, String> {
    use tokio::io::AsyncReadExt;
    const LIMIT: u64 = 10 * 1024 * 1024;
    let Some(file) = rfd::AsyncFileDialog::new()
        .set_parent(&window)
        .add_filter("YAML", &["yaml", "yml"])
        .pick_file()
        .await
    else {
        return Ok(None);
    };
    let path = file.path();
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("yaml") || ext.eq_ignore_ascii_case("yml"))
    {
        return Err("A YAML profile is required".into());
    }
    let input = tokio::fs::File::open(path)
        .await
        .map_err(|_| "Cannot read selected profile")?;
    if !input.metadata().await.is_ok_and(|meta| meta.is_file()) {
        return Err("Cannot read selected profile".into());
    }
    let mut bytes = Vec::new();
    input
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| "Cannot read selected profile")?;
    if bytes.len() as u64 > LIMIT {
        return Err("Profile exceeds the 10 MiB limit".into());
    }
    let content = std::str::from_utf8(&bytes).map_err(|_| "Expected UTF-8 subscription YAML")?;
    Ok(Some(serde_json::json!({
        "name": file.file_name(),
        "content": content.trim_start_matches('\u{feff}')
    })))
}

#[tauri::command]
pub async fn add_profile_item(
    app: AppHandle,
    config: State<'_, ConfigState>,
    state: State<'_, ProfileState>,
    core: State<'_, CoreState>,
    item: Value,
) -> Result<Value, String> {
    let mut item = item
        .as_object()
        .cloned()
        .ok_or("profile item must be an object")?;
    if item.get("type").and_then(Value::as_str) == Some("remote") {
        let content = subscription::download(&mut item, &config, Some(&app)).await?;
        item.insert("file".into(), Value::String(content));
    }
    let _lock = state.mutation_lock.lock().await;
    if core.is_closing() {
        return Err("application is shutting down".into());
    }
    state.recover_pending_transaction(&config)?;
    let index = state.add_profile_locked(&config, &core, item).await?;
    app.emit("config://profiles-changed", index.clone())
        .map_err(|error| format!("failed to emit profile configuration change: {error}"))?;
    Ok(index)
}

#[tauri::command]
pub async fn download_override(
    config: State<'_, ConfigState>,
    url: String,
) -> Result<String, String> {
    let mut item = Map::new();
    item.insert("url".into(), url.into());
    let content = subscription::fetch_text(&mut item, &config).await?;
    if content.len() > 1024 * 1024 {
        return Err("Override exceeds 1 MiB".into());
    }
    Ok(content)
}

#[tauri::command]
pub async fn refresh_profile_item(
    app: AppHandle,
    config: State<'_, ConfigState>,
    state: State<'_, ProfileState>,
    core: State<'_, CoreState>,
    id: String,
) -> Result<Value, String> {
    let index = subscription::refresh(Some(&app), &state, &config, &core, &id, None).await?;
    app.emit("config://profiles-changed", &index)
        .map_err(|e| e.to_string())?;
    Ok(index)
}

fn ensure_editor_metadata(
    index: &Value,
    item: &Map<String, Value>,
    expected: &Value,
) -> Result<(), String> {
    let id = item
        .get("id")
        .and_then(Value::as_str)
        .ok_or("Missing profile ID")?;
    if profile_item(index, id)? != expected {
        return Err("profileChanged".into());
    }
    Ok(())
}

#[tauri::command]
pub async fn update_profile_item(
    app: AppHandle,
    core: State<'_, CoreState>,
    config: State<'_, ConfigState>,
    state: State<'_, ProfileState>,
    item: Value,
    expected: Value,
) -> Result<Value, String> {
    let item = item
        .as_object()
        .cloned()
        .ok_or_else(|| "profile item must be an object".to_string())?;
    if item.get("type").and_then(Value::as_str) == Some("remote") {
        if item.get("substore") == Some(&Value::Bool(true)) {
            crate::substore::validate(item.get("url").and_then(Value::as_str).unwrap_or_default())?;
        } else {
            subscription::url(&item)?;
        }
    }
    #[cfg(windows)]
    if subscription::source_changed(&item, &expected) {
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .ok_or("Missing profile ID")?
            .to_owned();
        let updated = subscription::refresh(
            Some(&app),
            &state,
            &config,
            &core,
            &id,
            Some((item, expected)),
        )
        .await?;
        app.emit("config://profiles-changed", &updated)
            .map_err(|e| e.to_string())?;
        return Ok(updated);
    }
    let _lock = state.mutation_lock.lock().await;
    state.recover_pending_transaction(&config)?;
    let previous = config.profile_index()?;
    ensure_editor_metadata(&previous, &item, &expected)?;
    let next = state.metadata_candidate(&config, item)?;
    #[cfg(windows)]
    if let Some(id) = expected["id"].as_str() {
        if next["current"] != id && expected["override"] != profile_item(&next, id)?["override"] {
            state
                .validate_candidate(&config, &core, &state.read_profile(id)?, id, &next)
                .await?;
        }
    }
    let changed = if let Some(id) = previous["current"].as_str() {
        profile_item(&previous, id)?["override"] != profile_item(&next, id)?["override"]
    } else {
        false
    };
    let index = if changed {
        state
            .activate_profile_selection_locked(previous, next, &config, &core)
            .await?
    } else {
        ProfileState::update_index(&config, next)?
    };
    app.emit("config://profiles-changed", index.clone())
        .map_err(|error| format!("failed to emit profile configuration change: {error}"))?;
    Ok(index)
}

#[tauri::command]
pub async fn remove_profile_item(
    app: AppHandle,
    config: State<'_, ConfigState>,
    state: State<'_, ProfileState>,
    core: State<'_, CoreState>,
    id: String,
    confirm_last: Option<bool>,
) -> Result<Value, String> {
    let _lock = state.mutation_lock.lock().await;
    state.recover_pending_transaction(&config)?;
    let old_index = config.profile_index()?;
    ensure_profile_exists(&old_index, &id)?;
    let last = old_index["current"] == id
        && old_index["items"]
            .as_array()
            .is_some_and(|items| items.len() == 1);
    #[cfg(windows)]
    if last {
        use tauri::Manager;
        if confirm_last != Some(true) {
            return Err("profileChanged".into());
        }
        // Release only this application's network session before switching to
        // the empty configuration. Never delete the file if cleanup fails.
        let proxy = app.state::<crate::sys::SystemProxyState>().snapshot().await;
        if proxy.enabled || proxy.recovering || config.app_config()?["sysProxy"]["enable"] == true {
            crate::sys::disable_system_proxy_before_stop(&app).await?;
        }
        crate::windows::tun::disable_for_empty_profile(&app, &state, &config, &core).await?;
    }
    #[cfg(not(windows))]
    {
        let _ = confirm_last;
        if last {
            return Err("cannot remove the only active profile".into());
        }
    }
    let index = remove_locked(&state, &config, &core, id, old_index).await?;
    app.emit("config://profiles-changed", index.clone())
        .map_err(|error| format!("failed to emit profile configuration change: {error}"))?;
    Ok(index)
}

async fn remove_locked(
    state: &ProfileState,
    config: &ConfigState,
    core: &CoreState,
    id: String,
    old_index: Value,
) -> Result<Value, String> {
    let path = state.profile_path(&id)?;
    let current = old_index["current"] == id;
    let mut index = old_index.clone();
    let items = index
        .get_mut("items")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| "profile index items must be an array".to_string())?;
    items.retain(|entry| entry.get("id").and_then(Value::as_str) != Some(&id));
    if current {
        if let Some(first) = items.first() {
            let replacement = first["id"]
                .as_str()
                .ok_or("Invalid replacement profile")?
                .to_owned();
            index["current"] = Value::String(replacement);
        } else {
            // First import checks for an absent key, not a null value.
            index
                .as_object_mut()
                .expect("validated profile index")
                .remove("current");
        }
    }

    if current {
        // An older installation can contain invalid inactive subscriptions.
        // Preflight in display order without disturbing the running core.
        #[cfg(windows)]
        if let Some(entries) = index["items"].as_array().filter(|items| items.len() > 1) {
            let mut selected = None;
            for entry in entries {
                let candidate = entry["id"].as_str().ok_or("Invalid replacement profile")?;
                let Ok(content) = state.read_profile(candidate) else {
                    continue;
                };
                if state
                    .validate_candidate(config, core, &content, candidate, &index)
                    .await
                    .is_ok()
                {
                    selected = Some(candidate.to_owned());
                    break;
                }
            }
            index["current"] = Value::String(selected.ok_or("No usable replacement profile")?);
        }
        state
            .activate_profile_selection_locked(old_index.clone(), index.clone(), config, core)
            .await?;
        if let Err(error) = fs::remove_file(&path) {
            return match state
                .activate_profile_selection_locked(index.clone(), old_index, config, core)
                .await
            {
                Ok(_) => Err(format!("failed to remove profile {id}: {error}")),
                Err(rollback_error) => Err(format!(
                    "failed to remove profile {id}: {error}; additionally failed to restore the previous active profile: {rollback_error}"
                )),
            };
        }
    } else {
        let staged = state.staged_profile_removal_path(&id)?;
        let staged_name = staged
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| "invalid staged profile removal file name".to_string())?
            .to_string();
        state.write_transaction(&serde_json::json!({
            "kind": "remove",
            "id": id,
            "old_index": old_index,
            "next_index": index,
            "staged": staged_name,
        }))?;
        if let Err(error) = fs::rename(&path, &staged) {
            state.clear_transaction()?;
            return Err(format!("failed to stage profile removal {id}: {error}"));
        }
        if let Err(error) = ProfileState::update_index(config, index.clone()) {
            let rollback = serde_json::json!({
                "kind": "remove-rollback",
                "id": id,
                "old_index": old_index,
                "next_index": index,
                "staged": staged_name,
            });
            if let Err(rollback_journal_error) = state.write_transaction(&rollback) {
                return Err(format!(
                    "{error}; the profile removal remains recoverable from its transaction journal because rollback could not be recorded: {rollback_journal_error}"
                ));
            }
            if let Err(rollback_error) = fs::rename(&staged, &path) {
                return Err(format!(
                    "{error}; the profile removal remains recoverable from its rollback journal: {rollback_error}"
                ));
            }
            state.clear_transaction()?;
            return Err(error);
        }
        if let Err(error) = fs::remove_file(&staged) {
            return Err(format!(
                "failed to finalize profile removal {id}; recovery will retry it: {error}"
            ));
        }
        state.clear_transaction()?;
    }
    Ok(index)
}

#[tauri::command]
pub async fn change_current_profile(
    app: AppHandle,
    config: State<'_, ConfigState>,
    profiles: State<'_, ProfileState>,
    core: State<'_, CoreState>,
    id: String,
) -> Result<Value, String> {
    let index = profiles.switch_current(&id, &config, &core).await?;
    app.emit("config://profiles-changed", index.clone())
        .map_err(|error| format!("failed to emit profile configuration change: {error}"))?;
    Ok(index)
}

#[tauri::command]
pub async fn set_profile_config(
    app: AppHandle,
    config_state: State<'_, ConfigState>,
    profiles: State<'_, ProfileState>,
    config: Value,
) -> Result<Value, String> {
    let index = profiles
        .reorder_profile_config(&config_state, config)
        .await?;
    app.emit("config://profiles-changed", index.clone())
        .map_err(|error| format!("failed to emit profile configuration change: {error}"))?;
    Ok(index)
}

#[cfg(all(test, unix))]
mod tests {
    use super::{parse_profile_yaml, validate_profile_id, ProfileState};
    use crate::{config::ConfigState, core::CoreState};
    use serde_json::json;
    use std::{
        fs,
        net::TcpListener,
        os::unix::fs::{symlink, PermissionsExt},
        sync::{mpsc, Arc},
    };

    fn validator(path: &std::path::Path) {
        fs::write(path, "#!/bin/sh\n[ \"$1\" = \"-t\" ] && exit 0\nexit 1\n").unwrap();
        let mut permissions = fs::metadata(path).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(path, permissions).unwrap();
    }

    fn fake_core(path: &std::path::Path) {
        fs::write(
            path,
            r#"#!/bin/sh
if [ "$1" = "-t" ]; then exit 0; fi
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
server.listen(8)
while True:
    connection, _ = server.accept()
    try:
        connection.recv(4096)
        connection.sendall(b'HTTP/1.1 200 OK\r\nContent-Length: 18\r\n\r\n{"version":"fake"}')
    except OSError:
        pass
    finally:
        connection.close()
PY
"#,
        )
        .unwrap();
        let mut permissions = fs::metadata(path).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(path, permissions).unwrap();
    }

    fn write_hot_reload_responses(
        listener: TcpListener,
        responses: &[Option<u16>],
    ) -> mpsc::Receiver<Vec<String>> {
        let responses = responses.to_vec();
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            use std::io::{Read, Write};

            let mut requests = Vec::with_capacity(responses.len());
            for status in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0_u8; 4096];
                let size = stream.read(&mut request).unwrap();
                requests.push(String::from_utf8_lossy(&request[..size]).into_owned());
                if let Some(status) = status {
                    stream
                        .write_all(
                            format!(
                                "HTTP/1.1 {status} Test\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            )
                            .as_bytes(),
                        )
                        .unwrap();
                }
            }
            sender.send(requests).unwrap();
        });
        receiver
    }

    #[test]
    fn profile_ids_cannot_escape_the_profile_directory() {
        for id in ["", "../outside", "a/b", ".", "profile.yaml"] {
            assert!(validate_profile_id(id).is_err(), "{id} should be rejected");
        }
    }

    #[test]
    fn profile_yaml_is_an_object_and_cannot_own_the_controller() {
        let config = parse_profile_yaml(
            "external-controller: evil.example:9090\nsecret: leaked\nproxies: []\n",
            "profile",
        )
        .unwrap();
        assert!(config.get("external-controller").is_none());
        assert!(config.get("secret").is_none());
        assert!(parse_profile_yaml("- invalid", "profile").is_err());
    }

    #[test]
    fn setting_and_getting_a_profile_never_returns_runtime_owned_controller_fields() {
        let directory = tempfile::tempdir().unwrap();
        let state = ProfileState::new(directory.path().to_path_buf());
        state
            .write_profile(
                "local",
                "secret: should-not-persist\nexternal-controller: attacker:9090\nexternal-controller-pipe: /tmp/controller\nexternal-controller-unix: /tmp/controller.sock\nexternal-ui: https://attacker.example/ui\nexternal-ui-name: attacker\nexternal-ui-url: https://attacker.example/ui.zip\nmode: rule\n",
            )
            .unwrap();

        let stored = fs::read_to_string(directory.path().join("profiles/local.yaml")).unwrap();
        let returned = state.read_profile("local").unwrap();
        for forbidden in [
            "secret",
            "external-controller",
            "external-ui",
            "attacker",
            "/tmp/controller",
        ] {
            assert!(
                !stored.contains(forbidden),
                "stored profile exposed {forbidden}"
            );
            assert!(
                !returned.contains(forbidden),
                "get_profile_str would expose {forbidden}"
            );
        }
        assert!(returned.contains("mode: rule"));
    }

    #[test]
    fn profile_files_are_regular_files_only() {
        let directory = tempfile::tempdir().unwrap();
        let state = ProfileState::new(directory.path().to_path_buf());
        fs::create_dir_all(directory.path().join("profiles")).unwrap();
        fs::write(directory.path().join("outside.yaml"), "proxies: []").unwrap();
        symlink(
            directory.path().join("outside.yaml"),
            directory.path().join("profiles/linked.yaml"),
        )
        .unwrap();
        assert!(state.read_profile("linked").is_err());
    }

    #[test]
    fn selected_profile_is_merged_under_controlled_configuration() {
        let directory = tempfile::tempdir().unwrap();
        let state = ProfileState::new(directory.path().to_path_buf());
        let config = ConfigState::new(directory.path().to_path_buf());
        state
            .write_profile(
                "local",
                "mixed-port: 65535\nexternal-controller: attacker:9090\nproxies:\n  - name: Local\n",
            )
            .unwrap();
        config
            .set_profile_index(json!({
                "current": "local",
                "items": [{ "id": "local", "name": "Local", "type": "local" }]
            }))
            .unwrap();

        let runtime = state.selected_runtime_config(&config).unwrap();
        assert_eq!(runtime["mixed-port"], 7890);
        assert_eq!(runtime["proxies"][0]["name"], "Local");
        assert_eq!(runtime["external-controller"], "");
    }

    #[test]
    fn selected_runtime_candidate_merges_profile_and_base_without_persisting_controlled_config() {
        let directory = tempfile::tempdir().unwrap();
        let state = ProfileState::new(directory.path().join("profiles-root"));
        let config = ConfigState::new(directory.path().join("config-root"));
        state
            .write_profile(
                "local",
                "mode: rule\nipv6: false\nproxies:\n  - name: Local\n",
            )
            .unwrap();
        fs::create_dir_all(state.root.join("overrides")).unwrap();
        fs::write(
            state.root.join("overrides/base.yaml"),
            "ipv6: true\nlog-level: warning\n",
        )
        .unwrap();
        config
            .set_profile_index(json!({
                "current": "local",
                "items": [{ "id": "local", "name": "Local", "type": "local" }]
            }))
            .unwrap();
        config
            .patch_controlled_mihomo_config(json!({
                "mode": "direct",
                "tun": { "enable": false }
            }))
            .unwrap();

        let runtime = state
            .selected_runtime_config_with_controlled(
                &config,
                json!({
                    "mode": "global",
                    "mixed-port": 7890,
                    "tun": { "enable": true }
                }),
            )
            .unwrap();

        assert_eq!(runtime["mode"], "global");
        assert_eq!(runtime["ipv6"], true);
        assert_eq!(runtime["log-level"], "warning");
        assert_eq!(runtime["proxies"][0]["name"], "Local");
        assert_eq!(runtime["tun"]["enable"], true);
        let persisted = config.controlled_mihomo_config().unwrap();
        assert_eq!(persisted["mode"], "direct");
        assert_eq!(persisted["tun"]["enable"], false);
    }

    #[test]
    fn disabled_sections_preserve_profile_and_overrides_cannot_replace_managed_fields() {
        let root = tempfile::tempdir().unwrap();
        let profiles = ProfileState::new(root.path().into());
        let original = json!({"dns":{"enable":false},"sniffer":{"enable":false}});
        let controlled = json!({"dns":{"enable":true},"sniffer":{"enable":true},"tun":{"enable":false,"dns-hijack":["any:53"]}});
        let catalog = json!({"items":[{"id":"a","global":true,"ext":"yaml","file":"secret: bad\nexternal-ui: hidden\ntun: {enable: true}"}]});
        let runtime = profiles
            .compose_profile(
                original,
                None,
                controlled,
                &json!({"controlDns":false,"controlSniff":false}),
                &catalog,
            )
            .unwrap();
        assert_eq!(runtime["dns"]["enable"], false);
        assert_eq!(runtime["sniffer"]["enable"], false);
        assert_eq!(runtime["tun"]["dns-hijack"], json!([]));
        assert_eq!(runtime["tun"]["enable"], false);
        assert!(runtime.get("external-ui").is_none());
        assert!(runtime.get("secret").is_none());
    }

    #[test]
    fn selected_runtime_candidate_rejects_a_non_object_controlled_value() {
        let directory = tempfile::tempdir().unwrap();
        let state = ProfileState::new(directory.path().join("profiles-root"));
        let config = ConfigState::new(directory.path().join("config-root"));
        state.write_profile("local", "mode: rule\n").unwrap();
        config
            .set_profile_index(json!({
                "current": "local",
                "items": [{ "id": "local", "name": "Local", "type": "local" }]
            }))
            .unwrap();

        let error = state
            .selected_runtime_config_with_controlled(&config, json!(["raw", "config"]))
            .unwrap_err();

        assert!(error.contains("Mihomo configuration patch must be a JSON object"));
    }

    #[tokio::test]
    async fn adding_the_first_local_profile_selects_it_only_after_candidate_activation() {
        let directory = tempfile::tempdir().unwrap();
        let profiles = ProfileState::new(directory.path().join("profiles-root"));
        let config = ConfigState::new(directory.path().join("config-root"));
        let sidecar = directory.path().join("validator");
        validator(&sidecar);
        let core = CoreState::for_test(directory.path().join("runtime"), sidecar);
        fs::create_dir_all(core.runtime_config_path().parent().unwrap()).unwrap();
        fs::write(core.runtime_config_path(), "mode: direct\n").unwrap();

        let index = profiles
            .add_profile_locked(
                &config,
                &core,
                json!({
                    "id": "first",
                    "name": "First",
                    "type": "local",
                    "file": "proxies:\n  - name: First\n"
                })
                .as_object()
                .unwrap()
                .clone(),
            )
            .await
            .unwrap();

        assert_eq!(index["current"], "first");
        assert_eq!(config.profile_index().unwrap()["current"], "first");
        assert!(profiles
            .read_profile("first")
            .unwrap()
            .contains("name: First"));
        assert!(fs::read_to_string(core.runtime_config_path())
            .unwrap()
            .contains("name: First"));
    }

    #[tokio::test]
    async fn uncertain_first_profile_hot_reload_preserves_the_published_file_for_recovery() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source");
        fs::create_dir_all(source.join("config")).unwrap();
        fs::write(
            source.join("config/app.yaml"),
            "useHotReloadProfile: true\n",
        )
        .unwrap();
        let config = ConfigState::new(source);
        let profiles = ProfileState::new(directory.path().join("profiles-root"));
        let sidecar = directory.path().join("validator");
        validator(&sidecar);
        let core = CoreState::for_test(directory.path().join("runtime"), sidecar);
        fs::create_dir_all(core.runtime_config_path().parent().unwrap()).unwrap();
        fs::write(core.runtime_config_path(), "mode: direct\n").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = write_hot_reload_responses(listener, &[None, None]);
        core.set_active_controller_for_test(port, Some("controller-secret".into()), 1)
            .await;

        let error = profiles
            .add_profile_locked(
                &config,
                &core,
                json!({
                    "id": "first",
                    "name": "First",
                    "type": "local",
                    "file": "proxies:\n  - name: First\n"
                })
                .as_object()
                .unwrap()
                .clone(),
            )
            .await
            .unwrap_err();

        assert!(error.contains("Mihomo's active configuration is uncertain"));
        assert_eq!(config.profile_index().unwrap(), json!({ "items": [] }));
        assert!(profiles.transaction_path().exists());
        assert!(profiles
            .read_profile("first")
            .unwrap()
            .contains("name: First"));
        assert_eq!(requests.recv().unwrap().len(), 2);

        profiles.recover_pending_transaction(&config).unwrap();

        assert_eq!(config.profile_index().unwrap()["current"], "first");
        assert_eq!(config.profile_index().unwrap()["items"][0]["id"], "first");
        assert!(profiles
            .read_profile("first")
            .unwrap()
            .contains("name: First"));
        assert!(!profiles.transaction_path().exists());
    }

    #[tokio::test]
    async fn adding_an_existing_profile_id_does_not_overwrite_its_file() {
        let directory = tempfile::tempdir().unwrap();
        let profiles = ProfileState::new(directory.path().join("profiles-root"));
        let config = ConfigState::new(directory.path().join("config-root"));
        let core = CoreState::for_test(
            directory.path().join("runtime"),
            directory.path().join("unused"),
        );
        profiles.write_profile("existing", "mode: rule\n").unwrap();
        config
            .set_profile_index(json!({
                "items": [{ "id": "existing", "name": "Existing", "type": "local" }]
            }))
            .unwrap();

        let error = profiles
            .add_profile_locked(
                &config,
                &core,
                json!({
                    "id": "existing",
                    "name": "Replacement",
                    "type": "local",
                    "file": "mode: global\n"
                })
                .as_object()
                .unwrap()
                .clone(),
            )
            .await
            .unwrap_err();

        assert!(error.contains("already exists"));
        assert_eq!(profiles.read_profile("existing").unwrap(), "mode: rule\n");
        assert_eq!(
            config.profile_index().unwrap()["items"][0]["name"],
            "Existing"
        );
    }

    #[tokio::test]
    async fn failed_profile_index_write_leaves_no_new_profile_file() {
        let directory = tempfile::tempdir().unwrap();
        let profiles = ProfileState::new(directory.path().join("profiles-root"));
        let config = ConfigState::new(directory.path().join("config-root"));
        let sidecar = directory.path().join("validator");
        validator(&sidecar);
        let core = CoreState::for_test(directory.path().join("runtime"), sidecar);
        config.profile_index().unwrap();
        config.fail_next_atomic_write_for_test();

        let error = profiles
            .add_profile_locked(
                &config,
                &core,
                json!({
                    "id": "new-profile",
                    "name": "New profile",
                    "type": "local",
                    "file": "mode: global\n"
                })
                .as_object()
                .unwrap()
                .clone(),
            )
            .await
            .unwrap_err();

        assert!(error.contains("injected atomic write failure"));
        let profile_directory = directory.path().join("profiles-root/profiles");
        assert!(!profile_directory.join("new-profile.yaml").exists());
        if profile_directory.exists() {
            assert!(!profile_directory.read_dir().unwrap().any(|entry| entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains("candidate")));
        }
        assert!(config.profile_index().unwrap()["items"]
            .as_array()
            .unwrap()
            .is_empty());
    }

    #[test]
    fn profile_metadata_cannot_change_type_or_break_the_profile_file_reference() {
        let directory = tempfile::tempdir().unwrap();
        let profiles = ProfileState::new(directory.path().to_path_buf());
        let config = ConfigState::new(directory.path().to_path_buf());
        profiles.write_profile("local", "mode: rule\n").unwrap();
        config
            .set_profile_index(json!({
                "current": "local",
                "items": [{ "id": "local", "name": "Local", "type": "local" }]
            }))
            .unwrap();

        let error = profiles
            .update_profile_metadata(
                &config,
                json!({ "id": "local", "name": "Remote now", "type": "remote" })
                    .as_object()
                    .unwrap()
                    .clone(),
            )
            .unwrap_err();
        assert!(error.contains("id and type cannot be changed"));
        assert_eq!(config.profile_index().unwrap()["current"], "local");
        assert_eq!(profiles.read_profile("local").unwrap(), "mode: rule\n");

        let updated = profiles
            .update_profile_metadata(
                &config,
                json!({ "id": "local", "name": "Renamed", "type": "local" })
                    .as_object()
                    .unwrap()
                    .clone(),
            )
            .unwrap();
        assert_eq!(updated["current"], "local");
        assert_eq!(updated["items"][0]["id"], "local");
        assert_eq!(updated["items"][0]["name"], "Renamed");
        assert_eq!(profiles.read_profile("local").unwrap(), "mode: rule\n");
    }

    #[test]
    fn pending_noncurrent_profile_add_recovers_the_file_and_index_together() {
        let directory = tempfile::tempdir().unwrap();
        let profiles = ProfileState::new(directory.path().to_path_buf());
        let config = ConfigState::new(directory.path().to_path_buf());
        profiles.write_profile("active", "mode: rule\n").unwrap();
        let old_index = json!({
            "current": "active",
            "items": [{ "id": "active", "name": "Active", "type": "local" }]
        });
        let next_index = json!({
            "current": "active",
            "items": [
                { "id": "active", "name": "Active", "type": "local" },
                { "id": "added", "name": "Added", "type": "local" }
            ]
        });
        config.set_profile_index(old_index.clone()).unwrap();
        let content = "mode: global\n";
        let staged = profiles.stage_profile("added", content).unwrap();
        let staged_name = staged.file_name().unwrap().to_str().unwrap();
        profiles
            .write_transaction(&json!({
                "kind": "add",
                "id": "added",
                "old_index": old_index,
                "next_index": next_index,
                "staged": staged_name,
                "content": "mode: global\n",
            }))
            .unwrap();

        profiles.recover_pending_transaction(&config).unwrap();

        assert_eq!(
            config.profile_index().unwrap()["items"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(profiles.read_profile("added").unwrap(), "mode: global\n");
        assert!(!profiles.transaction_path().exists());
        assert!(!staged.exists());
    }

    #[test]
    fn pending_noncurrent_profile_removal_recovers_the_index_and_staged_file() {
        let directory = tempfile::tempdir().unwrap();
        let profiles = ProfileState::new(directory.path().to_path_buf());
        let config = ConfigState::new(directory.path().to_path_buf());
        profiles.write_profile("active", "mode: rule\n").unwrap();
        profiles.write_profile("removed", "mode: global\n").unwrap();
        let old_index = json!({
            "current": "active",
            "items": [
                { "id": "active", "name": "Active", "type": "local" },
                { "id": "removed", "name": "Removed", "type": "local" }
            ]
        });
        let next_index = json!({
            "current": "active",
            "items": [{ "id": "active", "name": "Active", "type": "local" }]
        });
        config.set_profile_index(old_index.clone()).unwrap();
        let profile = profiles.profile_path("removed").unwrap();
        let staged = profiles.staged_profile_removal_path("removed").unwrap();
        let staged_name = staged.file_name().unwrap().to_str().unwrap();
        profiles
            .write_transaction(&json!({
                "kind": "remove",
                "id": "removed",
                "old_index": old_index,
                "next_index": next_index,
                "staged": staged_name,
            }))
            .unwrap();
        fs::rename(&profile, &staged).unwrap();

        profiles.recover_pending_transaction(&config).unwrap();

        assert_eq!(
            config.profile_index().unwrap()["items"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert!(!profile.exists());
        assert!(!staged.exists());
        assert!(!profiles.transaction_path().exists());
    }

    #[tokio::test]
    async fn rejected_active_profile_edit_preserves_profile_and_runtime() {
        let directory = tempfile::tempdir().unwrap();
        let profiles = ProfileState::new(directory.path().join("profiles-root"));
        let config = ConfigState::new(directory.path().join("config-root"));
        profiles.write_profile("active", "mode: rule\n").unwrap();
        config
            .set_profile_index(json!({
                "current": "active",
                "items": [{ "id": "active", "name": "Active", "type": "local" }]
            }))
            .unwrap();
        let sidecar = directory.path().join("rejecting-validator");
        fs::write(&sidecar, "#!/bin/sh\nexit 1\n").unwrap();
        let mut permissions = fs::metadata(&sidecar).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&sidecar, permissions).unwrap();
        let core = CoreState::for_test(directory.path().join("runtime"), sidecar);
        fs::create_dir_all(core.runtime_config_path().parent().unwrap()).unwrap();
        fs::write(core.runtime_config_path(), "mode: direct\n").unwrap();

        let error = profiles
            .set_profile_str_locked("active", "mode: global\n", &config, &core)
            .await
            .unwrap_err();

        assert!(error.contains("rejected"));
        assert_eq!(profiles.read_profile("active").unwrap(), "mode: rule\n");
        assert_eq!(
            fs::read_to_string(core.runtime_config_path()).unwrap(),
            "mode: direct\n"
        );
        assert_eq!(config.profile_index().unwrap()["current"], "active");
    }

    #[tokio::test]
    async fn failed_restart_validation_keeps_the_healthy_child_and_runtime() {
        let directory = tempfile::tempdir().unwrap();
        let profiles = ProfileState::new(directory.path().join("profiles-root"));
        let config = ConfigState::new(directory.path().join("config-root"));
        profiles.write_profile("active", "mode: rule\n").unwrap();
        config
            .set_profile_index(json!({
                "current": "active",
                "items": [{ "id": "active", "name": "Active", "type": "local" }]
            }))
            .unwrap();
        let sidecar = directory.path().join("fake-mihomo");
        fake_core(&sidecar);
        let core = CoreState::for_test(directory.path().join("runtime"), sidecar.clone());

        profiles
            .start_core_with_selected_profile(&config, &core)
            .await
            .unwrap();
        let old_runtime = fs::read_to_string(core.runtime_config_path()).unwrap();

        fs::write(
            &sidecar,
            "#!/bin/sh\n[ \"$1\" = \"-t\" ] && exit 1\nexit 1\n",
        )
        .unwrap();
        let mut permissions = fs::metadata(&sidecar).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&sidecar, permissions).unwrap();

        let error = profiles
            .restart_core_with_selected_profile(&config, &core)
            .await
            .unwrap_err();

        assert!(error.contains("rejected"));
        assert_eq!(
            core.snapshot_for_test().await.unwrap().status,
            crate::core::CoreStatus::Running
        );
        assert_eq!(
            fs::read_to_string(core.runtime_config_path()).unwrap(),
            old_runtime
        );
        core.stop_for_test().await.unwrap();
    }

    #[tokio::test]
    async fn active_profile_publish_failure_rolls_back_runtime_without_replacing_profile() {
        let directory = tempfile::tempdir().unwrap();
        let profiles = ProfileState::new(directory.path().join("profiles-root"));
        let config = ConfigState::new(directory.path().join("config-root"));
        profiles
            .write_profile("active", "proxies:\n  - name: Old\n")
            .unwrap();
        config
            .set_profile_index(json!({
                "current": "active",
                "items": [{ "id": "active", "name": "Active", "type": "local" }]
            }))
            .unwrap();
        let sidecar = directory.path().join("fake-mihomo");
        fake_core(&sidecar);
        let core = CoreState::for_test(directory.path().join("runtime"), sidecar);
        profiles
            .start_core_with_selected_profile(&config, &core)
            .await
            .unwrap();
        profiles.fail_next_profile_publish_for_test();

        let error = profiles
            .set_profile_str_locked("active", "proxies:\n  - name: Updated\n", &config, &core)
            .await
            .unwrap_err();

        assert!(error.contains("injected profile publish failure"));
        assert!(profiles
            .read_profile("active")
            .unwrap()
            .contains("name: Old"));
        let restored_runtime = fs::read_to_string(core.runtime_config_path()).unwrap();
        assert!(restored_runtime.contains("name: Old"));
        assert!(!restored_runtime.contains("name: Updated"));
        assert_eq!(
            core.snapshot_for_test().await.unwrap().status,
            crate::core::CoreStatus::Running
        );
        assert!(!profiles.transaction_path().exists());
        core.stop_for_test().await.unwrap();
    }

    #[test]
    fn pending_active_profile_edit_is_recovered_from_its_durable_staged_file() {
        let directory = tempfile::tempdir().unwrap();
        let profiles = ProfileState::new(directory.path().join("profiles-root"));
        let config = ConfigState::new(directory.path().join("config-root"));
        profiles.write_profile("active", "mode: rule\n").unwrap();
        config
            .set_profile_index(json!({
                "current": "active",
                "items": [{ "id": "active", "name": "Active", "type": "local" }]
            }))
            .unwrap();
        let staged = profiles.stage_profile("active", "mode: global\n").unwrap();
        let staged_name = staged.file_name().unwrap().to_str().unwrap();
        profiles
            .write_transaction(&json!({
                "kind": "edit",
                "id": "active",
                "staged": staged_name,
            }))
            .unwrap();

        profiles.recover_pending_transaction(&config).unwrap();

        assert_eq!(profiles.read_profile("active").unwrap(), "mode: global\n");
        assert!(!profiles.transaction_path().exists());
    }

    #[test]
    fn renamed_active_profile_edit_without_its_staged_file_is_safely_cleared() {
        let directory = tempfile::tempdir().unwrap();
        let profiles = ProfileState::new(directory.path().join("profiles-root"));
        let config = ConfigState::new(directory.path().join("config-root"));
        profiles.write_profile("active", "mode: global\n").unwrap();
        config
            .set_profile_index(json!({
                "current": "active",
                "items": [{ "id": "active", "name": "Active", "type": "local" }]
            }))
            .unwrap();
        profiles
            .write_transaction(&json!({
                "kind": "edit",
                "id": "active",
                "staged": ".active.missing.candidate",
                "content": "mode: global\n",
                // This is the crash window after rename and before the phase checkpoint.
                "phase": "staged",
            }))
            .unwrap();

        profiles.recover_pending_transaction(&config).unwrap();

        assert_eq!(profiles.read_profile("active").unwrap(), "mode: global\n");
        assert!(!profiles.transaction_path().exists());
    }

    #[tokio::test]
    async fn editing_a_running_active_profile_without_hot_reload_restarts_before_publishing() {
        let directory = tempfile::tempdir().unwrap();
        let profiles = ProfileState::new(directory.path().join("profiles-root"));
        let config = ConfigState::new(directory.path().join("config-root"));
        profiles.write_profile("active", "mode: rule\n").unwrap();
        config
            .set_profile_index(json!({
                "current": "active",
                "items": [{ "id": "active", "name": "Active", "type": "local" }]
            }))
            .unwrap();
        let sidecar = directory.path().join("fake-mihomo");
        fake_core(&sidecar);
        let core = CoreState::for_test(directory.path().join("runtime"), sidecar);
        profiles
            .start_core_with_selected_profile(&config, &core)
            .await
            .unwrap();
        profiles
            .set_profile_str_locked("active", "proxies:\n  - name: Updated\n", &config, &core)
            .await
            .unwrap();

        assert!(profiles
            .read_profile("active")
            .unwrap()
            .contains("name: Updated"));
        assert!(fs::read_to_string(core.runtime_config_path())
            .unwrap()
            .contains("name: Updated"));
        assert_eq!(
            core.snapshot_for_test().await.unwrap().status,
            crate::core::CoreStatus::Running
        );
        core.stop_for_test().await.unwrap();
    }

    #[tokio::test]
    async fn starting_and_switching_profiles_are_serialized_at_the_profile_boundary() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source");
        fs::create_dir_all(source.join("config")).unwrap();
        fs::write(
            source.join("config/app.yaml"),
            "useHotReloadProfile: true\n",
        )
        .unwrap();
        let config = Arc::new(ConfigState::new(source));
        let profiles = Arc::new(ProfileState::new(directory.path().join("profiles-root")));
        profiles
            .write_profile("old", "proxies:\n  - name: Old\n")
            .unwrap();
        profiles
            .write_profile("new", "proxies:\n  - name: New\n")
            .unwrap();
        config
            .set_profile_index(json!({
                "current": "old",
                "items": [
                    { "id": "old", "name": "Old", "type": "local" },
                    { "id": "new", "name": "New", "type": "local" }
                ]
            }))
            .unwrap();
        let sidecar = directory.path().join("fake-mihomo");
        fake_core(&sidecar);
        let core = CoreState::for_test(directory.path().join("runtime-root"), sidecar);
        let lifecycle_reached = Arc::new(tokio::sync::Barrier::new(2));
        let lifecycle_resume = Arc::new(tokio::sync::Notify::new());
        let switch_reached = Arc::new(tokio::sync::Barrier::new(2));
        let switch_resume = Arc::new(tokio::sync::Notify::new());
        profiles
            .pause_next_lifecycle_after_runtime_for_test(
                Arc::clone(&lifecycle_reached),
                Arc::clone(&lifecycle_resume),
            )
            .await;
        profiles
            .pause_next_switch_after_lock_for_test(
                Arc::clone(&switch_reached),
                Arc::clone(&switch_resume),
            )
            .await;

        let start_profiles = Arc::clone(&profiles);
        let start_config = Arc::clone(&config);
        let start_core = core.clone();
        let start = tokio::spawn(async move {
            start_profiles
                .start_core_with_selected_profile(&start_config, &start_core)
                .await
        });
        lifecycle_reached.wait().await;

        let switch_profiles = Arc::clone(&profiles);
        let switch_config = Arc::clone(&config);
        let switch_core = core.clone();
        let switching = tokio::spawn(async move {
            switch_profiles
                .switch_current("new", &switch_config, &switch_core)
                .await
        });

        lifecycle_resume.notify_one();
        switch_reached.wait().await;
        assert_eq!(
            start.await.unwrap().unwrap().status,
            crate::core::CoreStatus::Running
        );
        assert_eq!(config.profile_index().unwrap()["current"], "old");
        assert!(fs::read_to_string(core.runtime_config_path())
            .unwrap()
            .contains("name: Old"));

        switch_resume.notify_one();
        assert_eq!(switching.await.unwrap().unwrap()["current"], "new");
        assert!(fs::read_to_string(core.runtime_config_path())
            .unwrap()
            .contains("name: New"));
        core.stop_for_test().await.unwrap();
    }

    #[tokio::test]
    async fn running_profile_switch_without_hot_reload_restarts_before_committing_selection() {
        let directory = tempfile::tempdir().unwrap();
        let profiles = ProfileState::new(directory.path().to_path_buf());
        let config = ConfigState::new(directory.path().join("source"));
        profiles.write_profile("old", "mode: rule\n").unwrap();
        profiles
            .write_profile("new", "proxies:\n  - name: New\n")
            .unwrap();
        let old_index = json!({
            "current": "old",
            "items": [
                { "id": "old", "name": "Old", "type": "local" },
                { "id": "new", "name": "New", "type": "local" }
            ]
        });
        config.set_profile_index(old_index.clone()).unwrap();
        let sidecar = directory.path().join("fake-mihomo");
        fake_core(&sidecar);
        let core = CoreState::for_test(directory.path().join("runtime"), sidecar);
        profiles
            .start_core_with_selected_profile(&config, &core)
            .await
            .unwrap();
        profiles
            .switch_current("new", &config, &core)
            .await
            .unwrap();

        assert_eq!(config.profile_index().unwrap()["current"], "new");
        assert!(fs::read_to_string(core.runtime_config_path())
            .unwrap()
            .contains("name: New"));
        assert_eq!(
            core.snapshot_for_test().await.unwrap().status,
            crate::core::CoreStatus::Running
        );
        core.stop_for_test().await.unwrap();
    }

    #[tokio::test]
    async fn failed_hot_reload_restores_the_old_profile_index_and_runtime() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source");
        fs::create_dir_all(source.join("config")).unwrap();
        fs::write(
            source.join("config/app.yaml"),
            "useHotReloadProfile: true\n",
        )
        .unwrap();
        let config = ConfigState::new(source);
        let profiles = ProfileState::new(directory.path().to_path_buf());
        profiles.write_profile("old", "mode: rule\n").unwrap();
        profiles.write_profile("new", "mode: global\n").unwrap();
        let old_index = json!({
            "current": "old",
            "items": [
                { "id": "old", "name": "Old", "type": "local" },
                { "id": "new", "name": "New", "type": "local" }
            ]
        });
        config.set_profile_index(old_index.clone()).unwrap();
        let sidecar = directory.path().join("validator");
        validator(&sidecar);
        let core = CoreState::for_test(directory.path().join("runtime"), sidecar);
        fs::create_dir_all(core.runtime_config_path().parent().unwrap()).unwrap();
        fs::write(core.runtime_config_path(), "mode: direct\n").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = write_hot_reload_responses(listener, &[Some(500), Some(204)]);
        core.set_active_controller_for_test(port, Some("controller-secret".into()), 1)
            .await;

        let error = profiles
            .switch_current("new", &config, &core)
            .await
            .unwrap_err();

        assert!(error.contains("returned HTTP 500"));
        assert_eq!(config.profile_index().unwrap(), old_index);
        assert_eq!(
            fs::read_to_string(core.runtime_config_path()).unwrap(),
            "mode: direct\n"
        );
        let requests = requests.recv().unwrap();
        assert_eq!(requests.len(), 2);
        assert!(requests[0].contains("PUT /configs HTTP/1.1"));
        assert!(requests[0]
            .to_ascii_lowercase()
            .contains("authorization: bearer controller-secret"));
        assert!(requests[0].contains(&core.runtime_config_path().display().to_string()));
        assert!(requests[1]
            .to_ascii_lowercase()
            .contains("authorization: bearer controller-secret"));
        assert!(requests[1].contains(".profile-rollback."));
        assert!(!error.contains("controller-secret"));
    }

    #[tokio::test]
    async fn privileged_profile_hot_reload_fails_closed_without_publishing_selection() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source");
        fs::create_dir_all(source.join("config")).unwrap();
        fs::write(
            source.join("config/app.yaml"),
            "useHotReloadProfile: true\n",
        )
        .unwrap();
        let config = ConfigState::new(source);
        let profiles = ProfileState::new(directory.path().join("profiles-root"));
        profiles.write_profile("old", "mode: rule\n").unwrap();
        profiles.write_profile("new", "mode: global\n").unwrap();
        let old_index = json!({
            "current": "old",
            "items": [
                { "id": "old", "name": "Old", "type": "local" },
                { "id": "new", "name": "New", "type": "local" }
            ]
        });
        config.set_profile_index(old_index.clone()).unwrap();
        let sidecar = directory.path().join("validator");
        validator(&sidecar);
        let core = CoreState::for_test(directory.path().join("runtime"), sidecar);
        fs::create_dir_all(core.runtime_config_path().parent().unwrap()).unwrap();
        fs::write(core.runtime_config_path(), "mode: direct\n").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        core.set_privileged_controller_for_test(
            listener.local_addr().unwrap().port(),
            Some("root-generation-secret".into()),
            1,
        )
        .await;

        let error = profiles
            .switch_current("new", &config, &core)
            .await
            .unwrap_err();

        assert!(error.contains("unavailable while TUN is active"));
        assert_eq!(config.profile_index().unwrap(), old_index);
        assert_eq!(
            fs::read_to_string(core.runtime_config_path()).unwrap(),
            "mode: direct\n"
        );
        assert!(!profiles.transaction_path().exists());
        assert!(matches!(
            listener.accept(),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock
        ));
    }

    #[tokio::test]
    async fn failed_hot_reload_reports_an_uncertain_core_when_the_rollback_connection_fails() {
        let directory = tempfile::tempdir().unwrap();
        let sidecar = directory.path().join("validator");
        validator(&sidecar);
        let core = CoreState::for_test(directory.path().join("runtime"), sidecar);
        fs::create_dir_all(core.runtime_config_path().parent().unwrap()).unwrap();
        fs::write(core.runtime_config_path(), "mode: direct\n").unwrap();
        let candidate = core
            .stage_runtime_config(json!({ "mode": "global" }))
            .await
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = write_hot_reload_responses(listener, &[None, None]);
        core.set_active_controller_for_test(port, Some("controller-secret".into()), 1)
            .await;

        let error = core
            .hot_reload_staged_runtime_config(candidate, false)
            .await
            .unwrap_err();

        assert!(error.contains("Mihomo's active configuration is uncertain"));
        assert!(error.contains("Restart the core before changing profiles again"));
        assert!(!error.contains("controller-secret"));
        assert_eq!(
            fs::read_to_string(core.runtime_config_path()).unwrap(),
            "mode: direct\n"
        );
        assert_eq!(requests.recv().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn profile_config_command_only_accepts_a_reordering_of_existing_items() {
        let directory = tempfile::tempdir().unwrap();
        let state = ProfileState::new(directory.path().to_path_buf());
        let config = ConfigState::new(directory.path().to_path_buf());
        let initial = json!({
            "current": "first",
            "items": [
                { "id": "first", "name": "First", "type": "local" },
                { "id": "second", "name": "Second", "type": "local" }
            ]
        });
        config.set_profile_index(initial.clone()).unwrap();
        let reordered = json!({
            "current": "first",
            "items": [
                { "id": "second", "name": "Second", "type": "local" },
                { "id": "first", "name": "First", "type": "local" }
            ]
        });

        assert_eq!(
            state
                .reorder_profile_config(&config, reordered.clone())
                .await
                .unwrap(),
            reordered
        );
        let changed_selection = json!({
            "current": "second",
            "items": reordered["items"].clone()
        });
        assert!(state
            .reorder_profile_config(&config, changed_selection)
            .await
            .is_err());
        let changed_metadata = json!({
            "current": "first",
            "items": [
                { "id": "second", "name": "Changed", "type": "local" },
                { "id": "first", "name": "First", "type": "local" }
            ]
        });
        assert!(state
            .reorder_profile_config(&config, changed_metadata)
            .await
            .is_err());
        assert_eq!(config.profile_index().unwrap(), reordered);
    }
}
