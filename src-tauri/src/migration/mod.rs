use serde::{Deserialize, Serialize};
#[cfg(test)]
use std::sync::atomic::AtomicBool;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{SystemTime, UNIX_EPOCH},
};
use tauri::{AppHandle, Emitter, State};

const LEGACY_APP_NAMES: [&str; 4] = ["Clash Party", "Mihomo Party", "mihomo-party", "clash-party"];
const FILE_MAPPINGS: [(&str, &str); 4] = [
    ("config.yaml", "config/app.yaml"),
    ("mihomo.yaml", "config/mihomo.yaml"),
    ("profile.yaml", "profiles/index.yaml"),
    ("override.yaml", "overrides/index.yaml"),
];
const DIRECTORY_MAPPINGS: [(&str, &str); 5] = [
    ("profiles", "profiles"),
    ("override", "overrides"),
    ("themes", "themes"),
    ("rules", "rules"),
    ("substore", "substore"),
];
static TEMPORARY_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MigrationStatus {
    NotStarted,
    Running,
    Completed,
    Failed,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MigrationDecision {
    #[default]
    Pending,
    NoSource,
    Skipped,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MigrationError {
    pub code: String,
    pub message: String,
    pub retryable: bool,
}

impl MigrationError {
    fn new(code: impl Into<String>, message: impl Into<String>, retryable: bool) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            retryable,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MigrationState {
    #[serde(default)]
    pub attempt_id: Option<String>,
    pub status: MigrationStatus,
    #[serde(default)]
    pub decision: MigrationDecision,
    pub source: Option<String>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub copied: Vec<String>,
    pub skipped: Vec<String>,
    pub errors: Vec<MigrationError>,
    pub retryable: bool,
}

impl MigrationState {
    fn not_started() -> Self {
        Self {
            attempt_id: None,
            status: MigrationStatus::NotStarted,
            decision: MigrationDecision::Pending,
            source: None,
            started_at: None,
            finished_at: None,
            copied: Vec::new(),
            skipped: Vec::new(),
            errors: Vec::new(),
            retryable: false,
        }
    }

    fn running(source: &Path, attempt_id: String) -> Self {
        Self {
            attempt_id: Some(attempt_id),
            status: MigrationStatus::Running,
            decision: MigrationDecision::Pending,
            source: Some(source.display().to_string()),
            started_at: Some(timestamp()),
            finished_at: None,
            copied: Vec::new(),
            skipped: Vec::new(),
            errors: Vec::new(),
            retryable: false,
        }
    }

    fn fail(&mut self, error: MigrationError) {
        self.status = MigrationStatus::Failed;
        self.finished_at = Some(timestamp());
        self.retryable = error.retryable;
        self.errors.push(error);
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ActivationJournal {
    attempt_id: String,
    entries: Vec<ActivationEntry>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ActivationEntry {
    path: String,
    device: u64,
    inode: u64,
}

/// A filesystem-only migration service. Its source side is deliberately read-only;
/// all staging, state, and activation paths are children of `target_root`.
pub struct LegacyMigration {
    target_root: PathBuf,
    home: PathBuf,
    #[cfg(test)]
    fail_activation_after_first_file: AtomicBool,
    #[cfg(test)]
    fail_next_completed_state_write: AtomicBool,
    #[cfg(test)]
    fail_next_state_write: AtomicBool,
    #[cfg(test)]
    external_target_before_activation: Mutex<Option<(PathBuf, Vec<u8>)>>,
}

impl LegacyMigration {
    pub fn new(target_root: PathBuf, home: PathBuf) -> Self {
        Self {
            target_root,
            home,
            #[cfg(test)]
            fail_activation_after_first_file: AtomicBool::new(false),
            #[cfg(test)]
            fail_next_completed_state_write: AtomicBool::new(false),
            #[cfg(test)]
            fail_next_state_write: AtomicBool::new(false),
            #[cfg(test)]
            external_target_before_activation: Mutex::new(None),
        }
    }

    pub fn discover(&self) -> Result<Vec<PathBuf>, String> {
        discover_legacy_data_at(&self.home)
    }

    // Older builds did not look for Electron's hyphenated directory names.
    fn reconsider_missing_source(&self) -> Result<(), String> {
        let mut state = self.read_state()?;
        if state.status == MigrationStatus::NotStarted
            && state.decision == MigrationDecision::NoSource
            && !self.discover()?.is_empty()
        {
            state.decision = MigrationDecision::Pending;
            self.write_state(&state)?;
        }
        Ok(())
    }

    // Only on explicit import, move unchanged generated defaults out of the way.
    // Preserve edited configs, nonempty indexes and the original legacy tree.
    fn preserve_defaults(&self, source: &Path, attempt: &str) -> Result<(), String> {
        use crate::config::ConfigKind;
        for ((legacy, relative), kind) in FILE_MAPPINGS.into_iter().zip([
            ConfigKind::App,
            ConfigKind::Mihomo,
            ConfigKind::ProfileIndex,
            ConfigKind::OverrideIndex,
        ]) {
            let path = self.target_root.join(relative);
            if !fs::symlink_metadata(source.join(legacy)).is_ok_and(|m| m.is_file())
                || self.target_path_is_new_and_safe(Path::new(relative))?
                || !fs::symlink_metadata(&path).is_ok_and(|m| m.is_file())
                || fs::read(&path).map_err(|e| read_error(&path, e))?
                    != kind.default_yaml().as_bytes()
            {
                continue;
            }
            let dir = self
                .migration_directory()
                .join(format!("defaults-{attempt}"));
            fs::create_dir_all(&dir).map_err(|e| read_error(&dir, e))?;
            fs::rename(&path, dir.join(legacy)).map_err(|e| read_error(&path, e))?;
        }
        Ok(())
    }

    pub fn get_state(&self) -> Result<MigrationState, String> {
        let mut state = self.read_state().map_err(state_persistence_command_error)?;
        if state.status == MigrationStatus::Running {
            state.fail(MigrationError::new(
                "interrupted",
                "the previous migration attempt was interrupted before completion",
                true,
            ));
            self.write_state(&state)
                .map_err(state_persistence_command_error)?;
        }
        Ok(state)
    }

    pub fn run(&self, source: &Path) -> Result<MigrationState, String> {
        let current = self.read_state().map_err(state_persistence_command_error)?;
        if current.status == MigrationStatus::Completed {
            return Err(command_error(MigrationError::new(
                "migration_already_completed",
                "legacy migration has already completed",
                false,
            )));
        }

        let attempt_id = new_attempt_id();
        let discovered = match self.discover() {
            Ok(discovered) => discovered,
            Err(error) => {
                return self.record_initial_failure(
                    source,
                    &attempt_id,
                    MigrationError::new("source_discovery_failed", error, true),
                );
            }
        };
        if !discovered.iter().any(|known| known == source) {
            return self.record_initial_failure(
                source,
                &attempt_id,
                MigrationError::new(
                    "invalid_source",
                    format!(
                        "legacy source is not one of the discovered Clash Party data directories: {}",
                        source.display()
                    ),
                    false,
                ),
            );
        }
        if source == self.target_root || self.target_root.starts_with(source) {
            return self.record_initial_failure(
                source,
                &attempt_id,
                MigrationError::new(
                    "unsafe_source",
                    "migration target must not be inside the legacy source directory",
                    false,
                ),
            );
        }

        let mut state = MigrationState::running(source, attempt_id.clone());
        self.write_state(&state)
            .map_err(state_persistence_command_error)?;

        let staging = self.staging_path();
        let result = self.stage_and_activate(source, &staging, &mut state);
        match result {
            Ok(()) => {
                state.status = MigrationStatus::Completed;
                state.finished_at = Some(timestamp());
                state.retryable = false;
                if let Err(error) = self.write_state(&state) {
                    return self.rollback_after_final_state_failure(&staging, state, error);
                }
                self.remove_activation_journal()?;
                Ok(state)
            }
            Err(error) => {
                let message = error.to_string();
                match self.rollback_activation_journal() {
                    Ok(preserved) => record_ownership_mismatches(&mut state, preserved),
                    Err(rollback_error) => {
                        state.errors.push(MigrationError::new(
                            "activation_failed",
                            format!("failed to roll back activation after error: {rollback_error}"),
                            true,
                        ));
                    }
                }
                if let Err(retain_error) = self.retain_failed_staging(&staging) {
                    state.errors.push(MigrationError::new(
                        "activation_failed",
                        format!(
                            "failed to retain staged migration data after error: {retain_error}"
                        ),
                        true,
                    ));
                }
                state.fail(classify_migration_error(message));
                self.write_state(&state)
                    .map_err(state_persistence_command_error)?;
                Ok(state)
            }
        }
    }

    fn skip(&self) -> Result<MigrationState, String> {
        let mut current = self.get_state()?;
        if current.status != MigrationStatus::NotStarted {
            return Err(
                "a started migration must be recovered before choosing a fresh configuration"
                    .into(),
            );
        }
        current.decision = MigrationDecision::Skipped;
        self.write_state(&current)?;
        Ok(current)
    }

    fn allow_missing_config_initialization(&self) -> Result<(), String> {
        let state = self.get_state()?;
        if state.status == MigrationStatus::Completed
            || state.decision == MigrationDecision::NoSource
            || state.decision == MigrationDecision::Skipped
        {
            return Ok(());
        }
        if state.status != MigrationStatus::NotStarted {
            return Err(command_error(MigrationError::new(
                "migration_required",
                "a previous legacy migration must be retried before initializing new configuration",
                true,
            )));
        }

        let sources = self.discover()?;
        if sources.is_empty() {
            let mut state = state;
            state.decision = MigrationDecision::NoSource;
            self.write_state(&state)?;
            return Ok(());
        }

        Err(command_error(MigrationError::new(
            "migration_required",
            "legacy Clash Party data was found; choose a migration source before initializing new configuration",
            true,
        )))
    }

    fn record_initial_failure(
        &self,
        source: &Path,
        attempt_id: &str,
        error: MigrationError,
    ) -> Result<MigrationState, String> {
        let mut state = MigrationState::running(source, attempt_id.to_string());
        state.fail(error);
        self.write_state(&state)
            .map_err(state_persistence_command_error)?;
        Ok(state)
    }

    fn stage_and_activate(
        &self,
        source: &Path,
        staging: &Path,
        state: &mut MigrationState,
    ) -> Result<(), String> {
        fs::create_dir_all(staging).map_err(|error| {
            format!(
                "failed to create migration staging directory {}: {error}",
                staging.display()
            )
        })?;

        self.preserve_defaults(
            source,
            state.attempt_id.as_deref().ok_or("missing attempt id")?,
        )?;
        for (source_name, target_name) in FILE_MAPPINGS {
            self.stage_file_if_present(
                &source.join(source_name),
                Path::new(target_name),
                staging,
                state,
            )?;
        }
        for (source_name, target_name) in DIRECTORY_MAPPINGS {
            self.stage_directory_if_present(
                &source.join(source_name),
                Path::new(target_name),
                staging,
                state,
            )?;
        }

        validate_staging(staging)?;
        let journal = self.plan_activation(staging, state)?;
        self.write_activation_journal(&journal)?;
        self.activate_planned(staging, &journal, state)
    }

    fn stage_file_if_present(
        &self,
        source: &Path,
        relative_target: &Path,
        staging: &Path,
        state: &mut MigrationState,
    ) -> Result<(), String> {
        let metadata = match fs::symlink_metadata(source) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(read_error(source, error)),
        };
        reject_non_regular_source(source, &metadata)?;
        self.stage_regular_file(source, relative_target, staging, state)
    }

    fn stage_directory_if_present(
        &self,
        source: &Path,
        relative_target: &Path,
        staging: &Path,
        state: &mut MigrationState,
    ) -> Result<(), String> {
        let metadata = match fs::symlink_metadata(source) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(read_error(source, error)),
        };
        if metadata.file_type().is_symlink() {
            return Err(format!(
                "symbolic link is not permitted in legacy data: {}",
                source.display()
            ));
        }
        if !metadata.is_dir() {
            return Err(format!(
                "expected a directory in legacy data: {}",
                source.display()
            ));
        }
        self.stage_directory(source, relative_target, staging, state)
    }

    fn stage_directory(
        &self,
        source: &Path,
        relative_target: &Path,
        staging: &Path,
        state: &mut MigrationState,
    ) -> Result<(), String> {
        let mut entries = fs::read_dir(source)
            .map_err(|error| read_error(source, error))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| read_error(source, error))?;
        entries.sort_by_key(|entry| entry.file_name());

        for entry in entries {
            let source_path = entry.path();
            let target_path = relative_target.join(entry.file_name());
            let metadata = fs::symlink_metadata(&source_path)
                .map_err(|error| read_error(&source_path, error))?;
            if metadata.file_type().is_symlink() {
                return Err(format!(
                    "symbolic link is not permitted in legacy data: {}",
                    source_path.display()
                ));
            }
            if !metadata.is_dir() && !metadata.is_file() {
                return Err(format!(
                    "non-regular file is not permitted in legacy data: {}",
                    source_path.display()
                ));
            }
            if is_runtime_or_transient_path(&target_path) {
                state.skipped.push(target_path.display().to_string());
                continue;
            }
            if metadata.is_dir() {
                self.stage_directory(&source_path, &target_path, staging, state)?;
            } else {
                self.stage_regular_file(&source_path, &target_path, staging, state)?;
            }
        }
        Ok(())
    }

    fn stage_regular_file(
        &self,
        source: &Path,
        relative_target: &Path,
        staging: &Path,
        state: &mut MigrationState,
    ) -> Result<(), String> {
        let destination = self.target_root.join(relative_target);
        let relative = relative_target.display().to_string();
        if is_runtime_or_transient_path(relative_target) {
            state.skipped.push(relative);
            return Ok(());
        }
        if fs::symlink_metadata(&destination).is_ok() {
            state.skipped.push(relative);
            return Ok(());
        }
        let staged = staging.join(relative_target);
        if fs::symlink_metadata(&staged).is_ok() {
            state.skipped.push(relative);
            return Ok(());
        }
        copy_file_durably(source, &staged)?;
        state.copied.push(relative);
        Ok(())
    }

    fn plan_activation(
        &self,
        staging: &Path,
        state: &mut MigrationState,
    ) -> Result<ActivationJournal, String> {
        let mut staged_paths = Vec::new();
        collect_staged_files(staging, Path::new(""), &mut staged_paths)?;
        let mut entries = Vec::new();
        for relative in staged_paths {
            if self.target_path_is_new_and_safe(&relative)? {
                let staged = staging.join(&relative);
                let metadata =
                    fs::symlink_metadata(&staged).map_err(|error| read_error(&staged, error))?;
                let (device, inode) = file_identity(&metadata)?;
                entries.push(ActivationEntry {
                    path: relative.display().to_string(),
                    device,
                    inode,
                });
            } else {
                state.skipped.push(relative.display().to_string());
            }
        }
        Ok(ActivationJournal {
            attempt_id: state
                .attempt_id
                .clone()
                .ok_or_else(|| "migration attempt has no identifier".to_string())?,
            entries,
        })
    }

    fn target_path_is_new_and_safe(&self, relative: &Path) -> Result<bool, String> {
        let components = safe_relative_components(relative)?;
        let mut current = self.target_root.clone();
        validate_existing_directory_or_absent(&current)?;
        for (index, component) in components.iter().enumerate() {
            current.push(component);
            match fs::symlink_metadata(&current) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    return Err(format!(
                        "migration target contains a symbolic link: {}",
                        current.display()
                    ));
                }
                Ok(_) if index + 1 == components.len() => return Ok(false),
                Ok(metadata) if metadata.is_dir() => {}
                Ok(_) => {
                    return Err(format!(
                        "migration target parent is not a directory: {}",
                        current.display()
                    ));
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(true),
                Err(error) => return Err(read_error(&current, error)),
            }
        }
        Ok(false)
    }

    fn write_activation_journal(&self, journal: &ActivationJournal) -> Result<(), String> {
        let contents = serde_json::to_vec_pretty(journal)
            .map_err(|error| format!("failed to serialize activation journal: {error}"))?;
        atomic_write(&self.activation_journal_path(), &contents)
    }

    fn activate_planned(
        &self,
        staging: &Path,
        journal: &ActivationJournal,
        _state: &mut MigrationState,
    ) -> Result<(), String> {
        #[cfg(test)]
        self.materialize_external_target_for_test()?;

        // The index is consumed by the test-only activation failure injector.
        #[allow(clippy::unused_enumerate_index)]
        for (_index, entry) in journal.entries.iter().enumerate() {
            let relative = Path::new(&entry.path);
            let staged = staging.join(relative);
            let metadata =
                fs::symlink_metadata(&staged).map_err(|error| read_error(&staged, error))?;
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Err(format!(
                    "invalid staged migration file: {}",
                    staged.display()
                ));
            }
            if !identity_matches(&metadata, entry)? {
                return Err(format!(
                    "staged migration identity changed before activation: {}",
                    staged.display()
                ));
            }
            let destination = self.target_root.join(relative);
            self.create_target_parent_if_safe(relative)?;
            if fs::symlink_metadata(&destination).is_ok() {
                return Err(format!(
                    "planned migration target already exists: {}",
                    destination.display()
                ));
            }
            fs::hard_link(&staged, &destination).map_err(|error| {
                format!(
                    "failed to activate {} at {}: {error}",
                    staged.display(),
                    destination.display()
                )
            })?;
            let target_metadata = fs::symlink_metadata(&destination)
                .map_err(|error| read_error(&destination, error))?;
            if !identity_matches(&target_metadata, entry)? {
                return Err(format!(
                    "activated target identity does not match journal: {}",
                    destination.display()
                ));
            }
            fs::remove_file(&staged).map_err(|error| {
                format!(
                    "failed to finalize staged file {}: {error}",
                    staged.display()
                )
            })?;

            #[cfg(test)]
            if _index == 0
                && self
                    .fail_activation_after_first_file
                    .swap(false, Ordering::SeqCst)
            {
                return Err("injected activation failure".into());
            }
        }
        Ok(())
    }

    fn create_target_parent_if_safe(&self, relative: &Path) -> Result<(), String> {
        let components = safe_relative_components(relative)?;
        let parent_components = &components[..components.len().saturating_sub(1)];
        let mut current = self.target_root.clone();
        validate_existing_directory_or_absent(&current)?;
        for component in parent_components {
            current.push(component);
            match fs::symlink_metadata(&current) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    return Err(format!(
                        "migration target contains a symbolic link: {}",
                        current.display()
                    ));
                }
                Ok(metadata) if metadata.is_dir() => {}
                Ok(_) => {
                    return Err(format!(
                        "migration target parent is not a directory: {}",
                        current.display()
                    ));
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    fs::create_dir_all(&current).map_err(|error| {
                        format!(
                            "failed to create migration destination {}: {error}",
                            current.display()
                        )
                    })?;
                }
                Err(error) => return Err(read_error(&current, error)),
            }
        }
        Ok(())
    }

    fn rollback_after_final_state_failure(
        &self,
        staging: &Path,
        mut state: MigrationState,
        error: String,
    ) -> Result<MigrationState, String> {
        let preserved = self
            .rollback_activation_journal()
            .map_err(state_persistence_command_error)?;
        let _ = self.retain_failed_staging(staging);
        record_ownership_mismatches(&mut state, preserved);
        state.fail(MigrationError::new("state_persistence_failed", error, true));
        self.write_state(&state)
            .map_err(state_persistence_command_error)?;
        Ok(state)
    }

    fn recover_activation(&self) -> Result<(), String> {
        let mut state = self.read_state()?;
        let Some(journal) = self.read_activation_journal()? else {
            return self.normalize_interrupted_state(&mut state);
        };
        if state.status == MigrationStatus::Completed
            && state.attempt_id.as_deref() == Some(journal.attempt_id.as_str())
        {
            return self.remove_activation_journal();
        }

        let preserved = self.rollback_activation_journal()?;
        state.attempt_id = Some(journal.attempt_id);
        record_ownership_mismatches(&mut state, preserved);
        state.fail(MigrationError::new(
            "interrupted_activation",
            "an interrupted activation was rolled back before configuration initialization",
            true,
        ));
        self.write_state(&state)
    }

    fn normalize_interrupted_state(&self, state: &mut MigrationState) -> Result<(), String> {
        if state.status == MigrationStatus::Running {
            state.fail(MigrationError::new(
                "interrupted_migration",
                "the previous migration attempt was interrupted before completion",
                true,
            ));
            self.write_state(state)?;
        }
        Ok(())
    }

    fn rollback_activation_journal(&self) -> Result<Vec<String>, String> {
        let Some(journal) = self.read_activation_journal()? else {
            return Ok(Vec::new());
        };
        let mut preserved = Vec::new();
        for entry in &journal.entries {
            let relative = Path::new(&entry.path);
            let _ = safe_relative_components(relative)?;
            let destination = self.target_root.join(relative);
            match fs::symlink_metadata(&destination) {
                Ok(metadata) if metadata.is_file() && identity_matches(&metadata, entry)? => {
                    fs::remove_file(&destination).map_err(|error| {
                        format!(
                            "failed to remove rolled-back migration file {}: {error}",
                            destination.display()
                        )
                    })?;
                    self.remove_empty_target_directories(relative)?;
                }
                Ok(_) => {
                    preserved.push(entry.path.clone());
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(read_error(&destination, error)),
            }
        }
        self.remove_activation_journal()?;
        Ok(preserved)
    }

    fn remove_empty_target_directories(&self, relative: &Path) -> Result<(), String> {
        let mut current = self.target_root.join(
            relative
                .parent()
                .ok_or_else(|| "migration path has no parent".to_string())?,
        );
        while current != self.target_root {
            match fs::remove_dir(&current) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) if error.kind() == io::ErrorKind::DirectoryNotEmpty => break,
                Err(error) => {
                    return Err(format!(
                        "failed to remove empty migration directory {}: {error}",
                        current.display()
                    ));
                }
            }
            if !current.pop() {
                break;
            }
        }
        Ok(())
    }

    fn staging_path(&self) -> PathBuf {
        self.migration_directory().join(format!(
            "staging-{}-{}-{}",
            std::process::id(),
            timestamp(),
            next_sequence()
        ))
    }

    fn retain_failed_staging(&self, staging: &Path) -> Result<(), String> {
        if fs::symlink_metadata(staging).is_err() {
            return Ok(());
        }
        let failed = self.migration_directory().join("failed");
        fs::create_dir_all(&failed)
            .map_err(|error| format!("failed to create {}: {error}", failed.display()))?;
        let name = staging.file_name().ok_or_else(|| {
            format!(
                "migration staging path has no filename: {}",
                staging.display()
            )
        })?;
        let destination = failed.join(name);
        fs::rename(staging, &destination).map_err(|error| {
            format!(
                "failed to retain staging directory {} at {}: {error}",
                staging.display(),
                destination.display()
            )
        })
    }

    fn migration_directory(&self) -> PathBuf {
        self.target_root.join("data/migration")
    }

    fn state_path(&self) -> PathBuf {
        self.migration_directory().join("state.json")
    }

    fn activation_journal_path(&self) -> PathBuf {
        self.migration_directory().join("activation.json")
    }

    fn read_activation_journal(&self) -> Result<Option<ActivationJournal>, String> {
        let path = self.activation_journal_path();
        match fs::read(&path) {
            Ok(contents) => serde_json::from_slice(&contents)
                .map(Some)
                .map_err(|error| {
                    format!(
                        "failed to parse activation journal {}: {error}",
                        path.display()
                    )
                }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(read_error(&path, error)),
        }
    }

    fn remove_activation_journal(&self) -> Result<(), String> {
        let path = self.activation_journal_path();
        match fs::remove_file(&path) {
            Ok(()) => sync_parent_directory(&path),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!(
                "failed to remove activation journal {}: {error}",
                path.display()
            )),
        }
    }

    fn read_state(&self) -> Result<MigrationState, String> {
        let path = self.state_path();
        match fs::read(&path) {
            Ok(contents) => serde_json::from_slice(&contents).map_err(|error| {
                format!(
                    "failed to parse migration state {}: {error}",
                    path.display()
                )
            }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                Ok(MigrationState::not_started())
            }
            Err(error) => Err(read_error(&path, error)),
        }
    }

    fn write_state(&self, state: &MigrationState) -> Result<(), String> {
        #[cfg(test)]
        if self.fail_next_state_write.swap(false, Ordering::SeqCst) {
            return Err("injected state persistence failure".into());
        }
        #[cfg(test)]
        if state.status == MigrationStatus::Completed
            && self
                .fail_next_completed_state_write
                .swap(false, Ordering::SeqCst)
        {
            return Err("injected state persistence failure".into());
        }
        let contents = serde_json::to_vec_pretty(state)
            .map_err(|error| format!("failed to serialize migration state: {error}"))?;
        atomic_write(&self.state_path(), &contents)
    }

    #[cfg(all(test, unix))]
    fn fail_activation_after_first_file_for_test(&self) {
        self.fail_activation_after_first_file
            .store(true, Ordering::SeqCst);
    }

    #[cfg(all(test, unix))]
    fn fail_next_completed_state_write_for_test(&self) {
        self.fail_next_completed_state_write
            .store(true, Ordering::SeqCst);
    }

    #[cfg(all(test, unix))]
    fn fail_next_state_write_for_test(&self) {
        self.fail_next_state_write.store(true, Ordering::SeqCst);
    }

    #[cfg(all(test, unix))]
    fn create_external_target_before_activation_for_test(&self, path: &str, contents: &[u8]) {
        *self.external_target_before_activation.lock().unwrap() =
            Some((PathBuf::from(path), contents.to_vec()));
    }

    #[cfg(test)]
    fn materialize_external_target_for_test(&self) -> Result<(), String> {
        let Some((relative, contents)) = self
            .external_target_before_activation
            .lock()
            .map_err(|_| "external target test hook lock was poisoned".to_string())?
            .take()
        else {
            return Ok(());
        };
        let destination = self.target_root.join(&relative);
        let parent = destination.parent().ok_or_else(|| {
            format!(
                "external test target has no parent: {}",
                destination.display()
            )
        })?;
        fs::create_dir_all(parent).map_err(|error| {
            format!(
                "failed to create external test target {}: {error}",
                parent.display()
            )
        })?;
        fs::write(&destination, contents).map_err(|error| {
            format!(
                "failed to create external test target {}: {error}",
                destination.display()
            )
        })
    }
}

pub struct LegacyMigrationState {
    migration: Arc<LegacyMigration>,
    command_lock: Arc<Mutex<()>>,
}

#[derive(Clone)]
pub struct MigrationConfigGate {
    migration: Arc<LegacyMigration>,
    command_lock: Arc<Mutex<()>>,
}

impl MigrationConfigGate {
    pub fn allow_missing_config_initialization(&self) -> Result<(), String> {
        let _lock = self
            .command_lock
            .lock()
            .map_err(|_| "legacy migration command lock was poisoned".to_string())?;
        self.migration.allow_missing_config_initialization()
    }
}

impl LegacyMigrationState {
    pub fn new(target_root: PathBuf, home: PathBuf) -> Result<Self, String> {
        let migration = Arc::new(LegacyMigration::new(target_root, home));
        migration.recover_activation()?;
        migration.reconsider_missing_source()?;
        Ok(Self {
            migration,
            command_lock: Arc::new(Mutex::new(())),
        })
    }

    pub fn config_gate(&self) -> MigrationConfigGate {
        MigrationConfigGate {
            migration: Arc::clone(&self.migration),
            command_lock: Arc::clone(&self.command_lock),
        }
    }

    pub(crate) fn allow_runtime_initialization(&self) -> Result<(), String> {
        let _lock = self
            .command_lock
            .lock()
            .map_err(|_| "legacy migration command lock was poisoned".to_string())?;
        self.migration.allow_missing_config_initialization()
    }
}

#[tauri::command]
pub fn get_legacy_migration_state(
    app: AppHandle,
    state: State<'_, LegacyMigrationState>,
) -> Result<MigrationState, String> {
    let _lock = state
        .command_lock
        .lock()
        .map_err(|_| "legacy migration command lock was poisoned".to_string())?;
    let migration_state = state.migration.get_state()?;
    app.emit("migration://state-changed", migration_state.clone())
        .map_err(|error| format!("failed to emit migration state change: {error}"))?;
    Ok(migration_state)
}

#[tauri::command]
pub fn skip_legacy_migration(
    app: AppHandle,
    state: State<'_, LegacyMigrationState>,
) -> Result<MigrationState, String> {
    let _lock = state
        .command_lock
        .lock()
        .map_err(|_| "legacy migration lock was poisoned")?;
    let current = state.migration.skip()?;
    app.emit("migration://state-changed", &current)
        .map_err(|e| e.to_string())?;
    Ok(current)
}

#[tauri::command]
pub fn discover_legacy_data(
    state: State<'_, LegacyMigrationState>,
) -> Result<Vec<PathBuf>, String> {
    state.migration.discover()
}

#[tauri::command]
pub fn run_legacy_migration(
    app: AppHandle,
    state: State<'_, LegacyMigrationState>,
    source: PathBuf,
) -> Result<MigrationState, String> {
    let _lock = state
        .command_lock
        .lock()
        .map_err(|_| "legacy migration command lock was poisoned".to_string())?;
    let migration_state = state.migration.run(&source)?;
    app.emit("migration://state-changed", migration_state.clone())
        .map_err(|error| format!("failed to emit migration state change: {error}"))?;
    Ok(migration_state)
}

pub fn discover_legacy_data_at(home: &Path) -> Result<Vec<PathBuf>, String> {
    // The legacy activation journal requires Unix file identity.
    if cfg!(windows) {
        return Ok(Vec::new());
    }
    let application_support = home.join("Library/Application Support");
    let mut roots = Vec::new();
    for app_name in LEGACY_APP_NAMES {
        let root = application_support.join(app_name);
        match fs::symlink_metadata(&root) {
            Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {
                roots.push(root)
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(read_error(&root, error)),
        }
    }
    Ok(roots)
}

fn collect_staged_files(
    directory: &Path,
    relative: &Path,
    paths: &mut Vec<PathBuf>,
) -> Result<(), String> {
    let mut entries = fs::read_dir(directory)
        .map_err(|error| read_error(directory, error))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| read_error(directory, error))?;
    entries.sort_by_key(|entry| entry.file_name());

    for entry in entries {
        let path = entry.path();
        let child_relative = relative.join(entry.file_name());
        let metadata = fs::symlink_metadata(&path).map_err(|error| read_error(&path, error))?;
        if metadata.file_type().is_symlink() || (!metadata.is_dir() && !metadata.is_file()) {
            return Err(format!(
                "invalid staged migration entry: {}",
                path.display()
            ));
        }
        if metadata.is_dir() {
            collect_staged_files(&path, &child_relative, paths)?;
        } else {
            paths.push(child_relative);
        }
    }
    Ok(())
}

fn safe_relative_components(path: &Path) -> Result<Vec<std::ffi::OsString>, String> {
    let mut components = Vec::new();
    for component in path.components() {
        match component {
            std::path::Component::Normal(component) => components.push(component.to_os_string()),
            _ => {
                return Err(format!(
                    "unsafe migration relative path: {}",
                    path.display()
                ))
            }
        }
    }
    if components.is_empty() {
        return Err("migration relative path must not be empty".into());
    }
    Ok(components)
}

fn validate_existing_directory_or_absent(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(format!(
            "migration target contains a symbolic link: {}",
            path.display()
        )),
        Ok(metadata) if metadata.is_dir() => Ok(()),
        Ok(_) => Err(format!(
            "migration target root is not a directory: {}",
            path.display()
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(read_error(path, error)),
    }
}

fn state_persistence_command_error(error: String) -> String {
    command_error(MigrationError::new("state_persistence_failed", error, true))
}

fn command_error(error: MigrationError) -> String {
    serde_json::to_string(&error).unwrap_or_else(|serialization_error| {
        format!(
            "{{\"code\":\"command_error_serialization_failed\",\"message\":\"{serialization_error}\",\"retryable\":true}}"
        )
    })
}

fn new_attempt_id() -> String {
    format!("{}-{}-{}", std::process::id(), timestamp(), next_sequence())
}

#[cfg(unix)]
fn file_identity(metadata: &fs::Metadata) -> Result<(u64, u64), String> {
    use std::os::unix::fs::MetadataExt;

    if !metadata.is_file() {
        return Err("migration identity requires a regular file".into());
    }
    Ok((metadata.dev(), metadata.ino()))
}

#[cfg(not(unix))]
fn file_identity(_metadata: &fs::Metadata) -> Result<(u64, u64), String> {
    Err("migration activation identity is unsupported on this platform".into())
}

fn identity_matches(metadata: &fs::Metadata, entry: &ActivationEntry) -> Result<bool, String> {
    let (device, inode) = file_identity(metadata)?;
    Ok(device == entry.device && inode == entry.inode)
}

fn record_ownership_mismatches(state: &mut MigrationState, paths: Vec<String>) {
    for path in paths {
        state.errors.push(MigrationError::new(
            "activation_ownership_mismatch",
            format!("left externally changed activation target in place: {path}"),
            true,
        ));
    }
}

fn validate_staging(staging: &Path) -> Result<(), String> {
    for relative in [
        "config/app.yaml",
        "config/mihomo.yaml",
        "profiles/index.yaml",
        "overrides/index.yaml",
    ] {
        validate_yaml_if_present(&staging.join(relative))?;
    }
    validate_profile_yamls(&staging.join("profiles"))
}

fn validate_profile_yamls(directory: &Path) -> Result<(), String> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(read_error(directory, error)),
    };
    for entry in entries {
        let entry = entry.map_err(|error| read_error(directory, error))?;
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path).map_err(|error| read_error(&path, error))?;
        if metadata.is_dir() {
            validate_profile_yamls(&path)?;
        } else if metadata.is_file() && is_yaml(&path) {
            validate_yaml_if_present(&path)?;
        }
    }
    Ok(())
}

fn validate_yaml_if_present(path: &Path) -> Result<(), String> {
    let contents = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(read_error(path, error)),
    };
    serde_yaml::from_str::<serde_json::Value>(&contents)
        .map(|_| ())
        .map_err(|error| format!("failed to validate YAML {}: {error}", path.display()))
}

fn is_yaml(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|value| value.to_str()),
        Some("yaml" | "yml")
    )
}

fn is_runtime_or_transient_path(path: &Path) -> bool {
    let components = path
        .components()
        .filter_map(|component| component.as_os_str().to_str())
        .map(|component| component.to_ascii_lowercase());

    for component in components {
        if matches!(
            component.as_str(),
            "log" | "logs" | "work" | "test" | "tasks" | "temp" | "cache" | "caches"
        ) {
            return true;
        }
        if component == ".pid"
            || component.ends_with(".pid")
            || matches!(component.as_str(), "core.pid" | "monitor.pid")
        {
            return true;
        }
        if component == "cache.db" {
            return true;
        }
    }
    false
}

fn classify_migration_error(message: String) -> MigrationError {
    let lower = message.to_ascii_lowercase();
    let (code, retryable) = if lower.contains("migration target")
        || lower.contains("activate")
        || lower.contains("injected activation")
        || lower.contains("finalize staged")
    {
        ("activation_failed", true)
    } else if lower.contains("symbolic link")
        || lower.contains("non-regular file")
        || lower.contains("expected a directory")
        || lower.contains("unsafe")
    {
        ("unsafe_source", false)
    } else if lower.contains("validate yaml") {
        ("validation_failed", true)
    } else if lower.contains("migration destination") {
        ("activation_failed", true)
    } else if lower.contains("migration state") {
        ("state_write_failed", true)
    } else if lower.contains("staged file")
        || lower.contains("failed to copy")
        || lower.contains("migration staging")
    {
        ("copy_failed", true)
    } else if lower.contains("failed to read") {
        ("source_read_failed", true)
    } else {
        ("migration_failed", true)
    };
    MigrationError::new(code, message, retryable)
}

fn reject_non_regular_source(path: &Path, metadata: &fs::Metadata) -> Result<(), String> {
    if metadata.file_type().is_symlink() {
        return Err(format!(
            "symbolic link is not permitted in legacy data: {}",
            path.display()
        ));
    }
    if metadata.is_file() {
        Ok(())
    } else {
        Err(format!(
            "non-regular file is not permitted in legacy data: {}",
            path.display()
        ))
    }
}

fn copy_file_durably(source: &Path, destination: &Path) -> Result<(), String> {
    let parent = destination.parent().ok_or_else(|| {
        format!(
            "staged migration path has no parent: {}",
            destination.display()
        )
    })?;
    fs::create_dir_all(parent).map_err(|error| {
        format!(
            "failed to create migration staging directory {}: {error}",
            parent.display()
        )
    })?;
    let mut input = File::open(source).map_err(|error| read_error(source, error))?;
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)
        .map_err(|error| {
            format!(
                "failed to create staged file {}: {error}",
                destination.display()
            )
        })?;
    let result = (|| {
        io::copy(&mut input, &mut output)
            .map_err(|error| format!("failed to copy {}: {error}", source.display()))?;
        output.sync_all().map_err(|error| {
            format!(
                "failed to sync staged file {}: {error}",
                destination.display()
            )
        })
    })();
    if result.is_err() {
        let _ = fs::remove_file(destination);
    }
    result
}

fn atomic_write(destination: &Path, contents: &[u8]) -> Result<(), String> {
    let parent = destination.parent().ok_or_else(|| {
        format!(
            "migration state path has no parent: {}",
            destination.display()
        )
    })?;
    fs::create_dir_all(parent).map_err(|error| {
        format!(
            "failed to create migration state directory {}: {error}",
            parent.display()
        )
    })?;
    let temporary = parent.join(format!(
        ".state-{}-{}-{}.tmp",
        std::process::id(),
        timestamp(),
        next_sequence()
    ));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(|error| {
                format!(
                    "failed to create migration state temp file {}: {error}",
                    temporary.display()
                )
            })?;
        file.write_all(contents).map_err(|error| {
            format!(
                "failed to write migration state {}: {error}",
                temporary.display()
            )
        })?;
        file.sync_all().map_err(|error| {
            format!(
                "failed to sync migration state {}: {error}",
                temporary.display()
            )
        })?;
        fs::rename(&temporary, destination).map_err(|error| {
            format!(
                "failed to replace migration state {} with {}: {error}",
                destination.display(),
                temporary.display()
            )
        })?;
        sync_parent_directory(destination)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

// Windows cannot open directories with File::open. The temporary file has
// already been flushed before its atomic replacement.
#[cfg(windows)]
fn sync_parent_directory(_: &Path) -> Result<(), String> {
    Ok(())
}

#[cfg(unix)]
fn sync_parent_directory(path: &Path) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("path has no parent for directory sync: {}", path.display()))?;
    File::open(parent)
        .and_then(|directory| directory.sync_all())
        .map_err(|error| format!("failed to sync directory {}: {error}", parent.display()))
}

fn read_error(path: &Path, error: io::Error) -> String {
    format!("failed to read {}: {error}", path.display())
}

fn timestamp() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .to_string()
}

fn next_sequence() -> u64 {
    TEMPORARY_SEQUENCE.fetch_add(1, Ordering::Relaxed)
}

#[cfg(all(test, unix))]
mod tests {
    use super::{
        discover_legacy_data_at, LegacyMigration, LegacyMigrationState, MigrationDecision,
        MigrationStatus,
    };
    use crate::config::{ConfigKind, ConfigStore};
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;

    fn legacy_root(home: &std::path::Path, app_name: &str) -> std::path::PathBuf {
        home.join("Library/Application Support").join(app_name)
    }

    #[test]
    fn discovers_only_existing_known_macos_application_support_roots() {
        let directory = tempfile::tempdir().unwrap();
        let home = directory.path().join("home");
        fs::create_dir_all(legacy_root(&home, "Clash Party")).unwrap();
        fs::create_dir_all(home.join("unrelated")).unwrap();

        assert_eq!(
            discover_legacy_data_at(&home).unwrap(),
            vec![legacy_root(&home, "Clash Party")]
        );
    }

    #[test]
    fn hyphenated_sources_preserve_explicit_skip_and_migrate_linked_files() {
        for name in ["mihomo-party", "clash-party"] {
            let dir = tempfile::tempdir().unwrap();
            let home = dir.path().join("home");
            let source = legacy_root(&home, name);
            let target = dir.path().join("target");
            for sub in ["override", "rules"] {
                fs::create_dir_all(source.join(sub)).unwrap();
            }
            fs::write(
                source.join("override.yaml"),
                "items: [{id: g, ext: yaml, global: true}]",
            )
            .unwrap();
            fs::write(source.join("override/g.yaml"), "ipv6: true").unwrap();
            fs::write(source.join("rules/p.yaml"), "prepend: ['DOMAIN,x,DIRECT']").unwrap();
            let service = LegacyMigrationState::new(target.clone(), home.clone()).unwrap();
            service.migration.skip().unwrap();
            let reopened = LegacyMigrationState::new(target, home.clone()).unwrap();
            assert_eq!(
                reopened.migration.get_state().unwrap().decision,
                MigrationDecision::Skipped
            );
            let dest = dir.path().join("import");
            let migration = LegacyMigration::new(dest.clone(), home);
            assert_eq!(
                migration.run(&source).unwrap().status,
                MigrationStatus::Completed
            );
            assert_eq!(
                fs::read(dest.join("overrides/g.yaml")).unwrap(),
                fs::read(source.join("override/g.yaml")).unwrap()
            );
            assert_eq!(
                fs::read(dest.join("rules/p.yaml")).unwrap(),
                fs::read(source.join("rules/p.yaml")).unwrap()
            );
        }
    }

    #[test]
    fn reoffers_missed_electron_source_and_preserves_user_edits() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let target = dir.path().join("target");
        let first = LegacyMigrationState::new(target.clone(), home.clone()).unwrap();
        let config = ConfigStore::new_with_migration_gate(target.clone(), first.config_gate());
        config.get(ConfigKind::ProfileIndex).unwrap();
        config.get(ConfigKind::App).unwrap();
        fs::write(target.join("config/app.yaml"), "custom: true").unwrap();
        let source = legacy_root(&home, "mihomo-party");
        fs::create_dir_all(source.join("profiles")).unwrap();
        fs::write(source.join("profiles/a.yaml"), "proxies: []").unwrap();
        fs::write(
            source.join("profile.yaml"),
            "current: a\nitems: [{id: a, type: local}]",
        )
        .unwrap();
        fs::write(source.join("config.yaml"), "custom: false").unwrap();
        let second = LegacyMigrationState::new(target.clone(), home).unwrap();
        assert_eq!(
            second.migration.get_state().unwrap().decision,
            MigrationDecision::Pending
        );
        assert_eq!(
            second.migration.run(&source).unwrap().status,
            MigrationStatus::Completed
        );
        assert_eq!(
            config.get(ConfigKind::ProfileIndex).unwrap()["current"],
            "a"
        );
        assert_eq!(
            fs::read_to_string(target.join("config/app.yaml")).unwrap(),
            "custom: true"
        );
    }

    #[test]
    fn successful_migration_preserves_source_bytes_and_uses_the_compatibility_layout() {
        let directory = tempfile::tempdir().unwrap();
        let home = directory.path().join("home");
        let source = legacy_root(&home, "Mihomo Party");
        let target = directory.path().join("target");
        fs::create_dir_all(source.join("profiles/nested")).unwrap();
        fs::write(source.join("config.yaml"), "appTheme: dark\n").unwrap();
        fs::write(source.join("profile.yaml"), "items: []\n").unwrap();
        fs::write(source.join("profiles/nested/example.yaml"), "proxies: []\n").unwrap();
        fs::write(source.join("profiles/nested/cache.db"), b"source bytes").unwrap();
        let source_before = fs::read(source.join("profiles/nested/cache.db")).unwrap();

        let migration = LegacyMigration::new(target.clone(), home);
        let state = migration.run(&source).unwrap();

        assert_eq!(state.status, MigrationStatus::Completed);
        assert_eq!(
            fs::read(source.join("profiles/nested/cache.db")).unwrap(),
            source_before
        );
        assert_eq!(
            fs::read_to_string(target.join("config/app.yaml")).unwrap(),
            "appTheme: dark\n"
        );
        assert_eq!(
            fs::read_to_string(target.join("profiles/index.yaml")).unwrap(),
            "items: []\n"
        );
        assert!(!target.join("profiles/nested/cache.db").exists());
        assert!(state
            .skipped
            .iter()
            .any(|path| path == "profiles/nested/cache.db"));
    }

    #[test]
    fn missing_config_waits_for_a_legacy_migration_decision() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("target");
        let home = directory.path().join("home");
        let source = home.join("Library/Application Support/Clash Party");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("mihomo.yaml"), "mode: direct\n").unwrap();
        let migration = LegacyMigrationState::new(target.clone(), home).unwrap();
        let config = ConfigStore::new_with_migration_gate(target.clone(), migration.config_gate());

        let error = config.get(ConfigKind::Mihomo).unwrap_err();
        assert!(error.contains("migration_required"));
        assert!(!target.join("config/mihomo.yaml").exists());

        migration.migration.run(&source).unwrap();
        assert_eq!(config.get(ConfigKind::Mihomo).unwrap()["mode"], "direct");
    }

    #[test]
    fn no_legacy_source_records_a_decision_before_default_config_is_written() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("target");
        let migration =
            LegacyMigrationState::new(target.clone(), directory.path().join("home")).unwrap();
        let config = ConfigStore::new_with_migration_gate(target.clone(), migration.config_gate());

        assert_eq!(config.get(ConfigKind::App).unwrap()["core"], "mihomo");
        assert_eq!(
            migration.migration.get_state().unwrap().decision,
            MigrationDecision::NoSource
        );
        assert!(target.join("config/app.yaml").is_file());
    }

    #[test]
    fn failed_migration_cannot_be_replaced_by_default_configuration() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("target");
        let home = directory.path().join("home");
        let source = legacy_root(&home, "Clash Party");
        fs::create_dir_all(source.join("profiles")).unwrap();
        fs::write(source.join("profiles/broken.yaml"), "proxies: [broken").unwrap();
        let migration = LegacyMigrationState::new(target.clone(), home).unwrap();
        let config = ConfigStore::new_with_migration_gate(target.clone(), migration.config_gate());

        assert_eq!(
            migration.migration.run(&source).unwrap().status,
            MigrationStatus::Failed
        );
        assert!(config
            .get(ConfigKind::App)
            .unwrap_err()
            .contains("migration_required"));
        assert!(!target.join("config/app.yaml").exists());
        assert!(migration.migration.skip().is_err());
        assert_eq!(
            migration.migration.get_state().unwrap().status,
            MigrationStatus::Failed
        );
    }

    #[test]
    fn explicit_skip_persists_and_allows_defaults_without_changing_legacy_data() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("target");
        let home = directory.path().join("home");
        let source = legacy_root(&home, "Clash Party");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("mihomo.yaml"), "mode: direct\n").unwrap();
        let migration = LegacyMigrationState::new(target.clone(), home.clone()).unwrap();
        assert_eq!(
            migration.migration.skip().unwrap().decision,
            MigrationDecision::Skipped
        );
        let reopened = LegacyMigrationState::new(target.clone(), home).unwrap();
        assert_eq!(
            reopened.migration.get_state().unwrap().decision,
            MigrationDecision::Skipped
        );
        let config = ConfigStore::new_with_migration_gate(target, reopened.config_gate());
        assert!(config.get(ConfigKind::Mihomo).is_ok());
        assert_eq!(
            fs::read_to_string(source.join("mihomo.yaml")).unwrap(),
            "mode: direct\n"
        );
    }

    #[test]
    fn invalid_profile_yaml_never_activates_staging_and_records_a_retryable_failure() {
        let directory = tempfile::tempdir().unwrap();
        let home = directory.path().join("home");
        let source = legacy_root(&home, "Clash Party");
        let target = directory.path().join("target");
        fs::create_dir_all(source.join("profiles")).unwrap();
        fs::write(source.join("profiles/broken.yaml"), "proxies: [broken").unwrap();

        let migration = LegacyMigration::new(target.clone(), home);
        let state = migration.run(&source).unwrap();

        assert_eq!(state.status, MigrationStatus::Failed);
        assert!(state.retryable);
        assert!(state.errors.iter().any(|error| {
            error.code == "validation_failed"
                && error.message.contains("broken.yaml")
                && error.retryable
        }));
        assert!(!target.join("profiles/broken.yaml").exists());
        assert!(target.join("data/migration/failed").is_dir());
    }

    #[test]
    fn existing_target_files_are_skipped_without_being_overwritten() {
        let directory = tempfile::tempdir().unwrap();
        let home = directory.path().join("home");
        let source = legacy_root(&home, "Clash Party");
        let target = directory.path().join("target");
        fs::create_dir_all(&source).unwrap();
        fs::create_dir_all(target.join("config")).unwrap();
        fs::write(source.join("config.yaml"), "appTheme: source\n").unwrap();
        fs::write(target.join("config/app.yaml"), "appTheme: target\n").unwrap();

        let migration = LegacyMigration::new(target.clone(), home);
        let state = migration.run(&source).unwrap();

        assert_eq!(state.status, MigrationStatus::Completed);
        assert_eq!(
            fs::read_to_string(target.join("config/app.yaml")).unwrap(),
            "appTheme: target\n"
        );
        assert!(state.skipped.iter().any(|path| path == "config/app.yaml"));
    }

    #[test]
    fn runtime_and_transient_profile_entries_are_skipped_recursively() {
        let directory = tempfile::tempdir().unwrap();
        let home = directory.path().join("home");
        let source = legacy_root(&home, "Clash Party");
        let target = directory.path().join("target");
        fs::create_dir_all(source.join("profiles/nested/cache")).unwrap();
        fs::create_dir_all(source.join("profiles/nested/temp")).unwrap();
        fs::write(source.join("profiles/persistent.yaml"), "proxies: []\n").unwrap();
        fs::write(source.join("profiles/cache.db"), b"cache").unwrap();
        fs::write(
            source.join("profiles/nested/cache/entry.yaml"),
            "proxies: []\n",
        )
        .unwrap();
        fs::write(
            source.join("profiles/nested/temp/entry.yaml"),
            "proxies: []\n",
        )
        .unwrap();
        fs::write(source.join("profiles/nested/monitor.pid"), "123").unwrap();

        let migration = LegacyMigration::new(target.clone(), home);
        let state = migration.run(&source).unwrap();

        assert_eq!(state.status, MigrationStatus::Completed);
        assert!(target.join("profiles/persistent.yaml").is_file());
        for path in [
            "profiles/cache.db",
            "profiles/nested/cache",
            "profiles/nested/temp",
            "profiles/nested/monitor.pid",
        ] {
            assert!(!target.join(path).exists(), "{path} must not be activated");
            assert!(state.skipped.iter().any(|skipped| skipped == path));
        }
    }

    #[test]
    fn unknown_source_is_reported_as_a_non_retryable_structured_error() {
        let directory = tempfile::tempdir().unwrap();
        let home = directory.path().join("home");
        let target = directory.path().join("target");
        let source = directory.path().join("unrelated");
        fs::create_dir_all(&source).unwrap();

        let migration = LegacyMigration::new(target, home);
        let state = migration.run(&source).unwrap();

        assert_eq!(state.status, MigrationStatus::Failed);
        assert!(!state.retryable);
        assert!(state.errors.iter().any(|error| {
            error.code == "invalid_source"
                && !error.retryable
                && error.message.contains("unrelated")
        }));
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_legacy_files_are_rejected_without_activation() {
        use std::os::unix::fs::symlink;

        let directory = tempfile::tempdir().unwrap();
        let home = directory.path().join("home");
        let source = legacy_root(&home, "Clash Party");
        let target = directory.path().join("target");
        fs::create_dir_all(source.join("profiles")).unwrap();
        fs::write(directory.path().join("outside.yaml"), "proxies: []\n").unwrap();
        symlink(
            directory.path().join("outside.yaml"),
            source.join("profiles/link.yaml"),
        )
        .unwrap();

        let migration = LegacyMigration::new(target.clone(), home);
        let state = migration.run(&source).unwrap();

        assert_eq!(state.status, MigrationStatus::Failed);
        assert!(state.errors.iter().any(|error| {
            error.code == "unsafe_source"
                && error.message.contains("symbolic link")
                && !error.retryable
        }));
        assert!(!target.join("profiles/link.yaml").exists());
    }

    #[cfg(unix)]
    #[test]
    fn transient_named_symlink_is_rejected_before_the_transient_filter() {
        use std::os::unix::fs::symlink;

        let directory = tempfile::tempdir().unwrap();
        let home = directory.path().join("home");
        let source = legacy_root(&home, "Clash Party");
        let target = directory.path().join("target");
        fs::create_dir_all(source.join("profiles")).unwrap();
        fs::create_dir_all(directory.path().join("outside-cache")).unwrap();
        symlink(
            directory.path().join("outside-cache"),
            source.join("profiles/cache"),
        )
        .unwrap();

        let migration = LegacyMigration::new(target.clone(), home);
        let state = migration.run(&source).unwrap();

        assert_eq!(state.status, MigrationStatus::Failed);
        assert!(!state.retryable);
        assert!(state
            .errors
            .iter()
            .any(|error| error.code == "unsafe_source" && !error.retryable));
        assert!(!state.skipped.iter().any(|path| path == "profiles/cache"));
        assert!(!target.join("profiles/cache").exists());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn transient_named_fifo_is_rejected_before_the_transient_filter() {
        use std::process::Command;

        let directory = tempfile::tempdir().unwrap();
        let home = directory.path().join("home");
        let source = legacy_root(&home, "Clash Party");
        let target = directory.path().join("target");
        fs::create_dir_all(source.join("profiles")).unwrap();
        let fifo = source.join("profiles/monitor.pid");
        assert!(Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success());

        let migration = LegacyMigration::new(target.clone(), home);
        let state = migration.run(&source).unwrap();

        assert_eq!(state.status, MigrationStatus::Failed);
        assert!(!state.retryable);
        assert!(state
            .errors
            .iter()
            .any(|error| error.code == "unsafe_source" && !error.retryable));
        assert!(!state
            .skipped
            .iter()
            .any(|path| path == "profiles/monitor.pid"));
        assert!(!target.join("profiles/monitor.pid").exists());
    }

    #[test]
    fn injected_activation_failure_rolls_back_all_planned_targets() {
        let directory = tempfile::tempdir().unwrap();
        let home = directory.path().join("home");
        let source = legacy_root(&home, "Clash Party");
        let target = directory.path().join("target");
        fs::create_dir_all(source.join("profiles")).unwrap();
        fs::write(source.join("config.yaml"), "appTheme: dark\n").unwrap();
        fs::write(source.join("profiles/one.yaml"), "proxies: []\n").unwrap();

        let migration = LegacyMigration::new(target.clone(), home);
        migration.fail_activation_after_first_file_for_test();
        let state = migration.run(&source).unwrap();

        assert_eq!(state.status, MigrationStatus::Failed);
        assert!(state.retryable);
        assert!(state
            .errors
            .iter()
            .any(|error| error.code == "activation_failed" && error.retryable));
        assert!(!target.join("config/app.yaml").exists());
        assert!(!target.join("profiles/one.yaml").exists());
        assert!(!target.join("data/migration/activation.json").exists());
        assert!(target.join("data/migration/failed").is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn target_parent_symlink_is_rejected_without_writing_legacy_data() {
        use std::os::unix::fs::symlink;

        let directory = tempfile::tempdir().unwrap();
        let home = directory.path().join("home");
        let source = legacy_root(&home, "Clash Party");
        let target = directory.path().join("target");
        fs::create_dir_all(source.join("profiles")).unwrap();
        fs::create_dir_all(&target).unwrap();
        fs::write(source.join("profiles/ordinary.yaml"), "proxies: []\n").unwrap();
        symlink(&source, target.join("profiles")).unwrap();

        let migration = LegacyMigration::new(target.clone(), home);
        let state = migration.run(&source).unwrap();

        assert_eq!(state.status, MigrationStatus::Failed);
        assert!(source.join("profiles/ordinary.yaml").is_file());
        assert!(!source.join("ordinary.yaml").exists());
        assert!(!target.join("profiles/ordinary.yaml").exists());
        assert!(state
            .errors
            .iter()
            .any(|error| error.code == "activation_failed"));
    }

    #[test]
    fn completed_migration_refuses_a_second_run_without_mutating_files() {
        let directory = tempfile::tempdir().unwrap();
        let home = directory.path().join("home");
        let source = legacy_root(&home, "Clash Party");
        let target = directory.path().join("target");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("config.yaml"), "appTheme: dark\n").unwrap();

        let migration = LegacyMigration::new(target.clone(), home);
        assert_eq!(
            migration.run(&source).unwrap().status,
            MigrationStatus::Completed
        );
        let target_before = fs::read(target.join("config/app.yaml")).unwrap();
        let source_before = fs::read(source.join("config.yaml")).unwrap();

        let error = migration.run(&source).unwrap_err();

        assert!(error.contains("migration_already_completed"));
        assert_eq!(
            fs::read(target.join("config/app.yaml")).unwrap(),
            target_before
        );
        assert_eq!(fs::read(source.join("config.yaml")).unwrap(), source_before);
    }

    #[test]
    fn final_state_write_failure_rolls_back_and_persists_a_retryable_failure() {
        let directory = tempfile::tempdir().unwrap();
        let home = directory.path().join("home");
        let source = legacy_root(&home, "Clash Party");
        let target = directory.path().join("target");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("config.yaml"), "appTheme: dark\n").unwrap();

        let migration = LegacyMigration::new(target.clone(), home);
        migration.fail_next_completed_state_write_for_test();
        let state = migration.run(&source).unwrap();

        assert_eq!(state.status, MigrationStatus::Failed);
        assert!(state.retryable);
        assert!(state
            .errors
            .iter()
            .any(|error| error.code == "state_persistence_failed" && error.retryable));
        assert!(!target.join("config/app.yaml").exists());
        assert!(target.join("data/migration/state.json").is_file());
    }

    #[test]
    fn state_construction_recovers_an_interrupted_activation_before_config_can_read_it() {
        let directory = tempfile::tempdir().unwrap();
        let home = directory.path().join("home");
        let target = directory.path().join("target");
        fs::create_dir_all(target.join("config")).unwrap();
        fs::create_dir_all(target.join("data/migration")).unwrap();
        fs::write(target.join("config/app.yaml"), "partial: true\n").unwrap();
        let metadata = fs::metadata(target.join("config/app.yaml")).unwrap();
        fs::write(
            target.join("data/migration/activation.json"),
            serde_json::json!({
                "attemptId": "crashed-attempt",
                "entries": [{
                    "path": "config/app.yaml",
                    "device": metadata.dev(),
                    "inode": metadata.ino(),
                }],
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            target.join("data/migration/state.json"),
            r#"{"status":"running","source":"/legacy","startedAt":"0","finishedAt":null,"copied":[],"skipped":[],"errors":[],"retryable":false,"attemptId":"crashed-attempt"}"#,
        )
        .unwrap();

        let service = LegacyMigrationState::new(target.clone(), home).unwrap();
        let state = service.migration.get_state().unwrap();

        assert!(!target.join("config/app.yaml").exists());
        assert!(!target.join("data/migration/activation.json").exists());
        assert_eq!(state.status, MigrationStatus::Failed);
        assert!(state.retryable);
        assert!(state
            .errors
            .iter()
            .any(|error| error.code == "interrupted_activation" && error.retryable));
    }

    #[test]
    fn external_target_created_after_journal_is_preserved_during_activation_rollback() {
        let directory = tempfile::tempdir().unwrap();
        let home = directory.path().join("home");
        let source = legacy_root(&home, "Clash Party");
        let target = directory.path().join("target");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("config.yaml"), "appTheme: migrated\n").unwrap();

        let migration = LegacyMigration::new(target.clone(), home);
        migration.create_external_target_before_activation_for_test(
            "config/app.yaml",
            b"appTheme: external\n",
        );
        let state = migration.run(&source).unwrap();

        assert_eq!(state.status, MigrationStatus::Failed);
        assert_eq!(
            fs::read(target.join("config/app.yaml")).unwrap(),
            b"appTheme: external\n"
        );
        assert!(state
            .errors
            .iter()
            .any(|error| { error.code == "activation_ownership_mismatch" && error.retryable }));
    }

    #[test]
    fn state_construction_normalizes_running_state_without_an_activation_journal() {
        let directory = tempfile::tempdir().unwrap();
        let home = directory.path().join("home");
        let target = directory.path().join("target");
        fs::create_dir_all(target.join("data/migration")).unwrap();
        fs::write(
            target.join("data/migration/state.json"),
            r#"{"status":"running","source":"/legacy","startedAt":"0","finishedAt":null,"copied":[],"skipped":[],"errors":[],"retryable":false,"attemptId":"interrupted"}"#,
        )
        .unwrap();

        let service = LegacyMigrationState::new(target.clone(), home).unwrap();
        let state = service.migration.get_state().unwrap();

        assert!(!target.join("config/app.yaml").exists());
        assert_eq!(state.status, MigrationStatus::Failed);
        assert!(state.retryable);
        assert!(state
            .errors
            .iter()
            .any(|error| error.code == "interrupted_migration" && error.retryable));
    }

    #[test]
    fn completed_and_state_persistence_command_errors_are_structured_json() {
        let directory = tempfile::tempdir().unwrap();
        let home = directory.path().join("home");
        let source = legacy_root(&home, "Clash Party");
        let target = directory.path().join("target");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("config.yaml"), "appTheme: dark\n").unwrap();

        let completed = LegacyMigration::new(target.clone(), home.clone());
        completed.run(&source).unwrap();
        let error: super::MigrationError =
            serde_json::from_str(&completed.run(&source).unwrap_err()).unwrap();
        assert_eq!(error.code, "migration_already_completed");
        assert!(!error.retryable);

        let failing_target = directory.path().join("failing-target");
        let failing = LegacyMigration::new(failing_target, home);
        failing.fail_next_state_write_for_test();
        let error: super::MigrationError =
            serde_json::from_str(&failing.run(&source).unwrap_err()).unwrap();
        assert_eq!(error.code, "state_persistence_failed");
        assert!(error.retryable);
    }
}
