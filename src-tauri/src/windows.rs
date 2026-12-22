//! Windows x64 owns only the direct, unprivileged Mihomo process.
use crate::{
    config::ConfigState, core::CoreState, migration::LegacyMigrationState, profiles::ProfileState,
};
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::PathBuf,
    sync::OnceLock,
};
use tauri::{AppHandle, State};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};

const SHA256: &str = "2e50c1c4600730af9b6c6b580e9c549b3a112b110a53a8c23be0436b6eac04f7";

fn verified_sidecar() -> Result<PathBuf, String> {
    let path = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .with_file_name("mihomo.exe");
    let metadata = fs::symlink_metadata(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !metadata.is_file() || metadata.len() != 28_369_920 {
        return Err("Invalid packaged Windows x64 Mihomo executable".into());
    }
    let mut digest = Sha256::new();
    let mut file = fs::File::open(&path).map_err(|e| e.to_string())?;
    std::io::copy(&mut file, &mut digest).map_err(|e| e.to_string())?;
    if format!("{:x}", digest.finalize()) != SHA256 {
        return Err("Windows x64 Mihomo SHA-256 mismatch".into());
    }
    Ok(path)
}

pub fn packaged_core(app: &AppHandle, data: PathBuf) -> Result<CoreState, String> {
    Ok(CoreState::new(
        data,
        verified_sidecar()?,
        Some(app.clone()),
        None,
    ))
}

#[tauri::command]
pub async fn recover_windows_on_webview_ready(
    window: tauri::WebviewWindow,
    migration: State<'_, LegacyMigrationState>,
    profiles: State<'_, ProfileState>,
    config: State<'_, ConfigState>,
    core: State<'_, CoreState>,
) -> Result<(), String> {
    if window.label() != "main" {
        return Err("Startup recovery requires the main window".into());
    }
    migration.allow_runtime_initialization()?;
    let _guard = profiles.lock_mutations().await;
    profiles.recover_pending_transaction(&config)?;
    core.ensure_operation_with_runtime_config(profiles.selected_runtime_config(&config)?)
        .await
        .map(|_| ())
}

fn create_job() -> Result<OwnedHandle, String> {
    // SAFETY: unnamed, non-inheritable job. The handle is owned exactly once.
    unsafe {
        let raw = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if raw.is_null() {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let handle = OwnedHandle::from_raw_handle(raw);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if SetInformationJobObject(
            raw,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            std::mem::size_of_val(&limits) as u32,
        ) == 0
        {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(handle)
    }
}

pub fn track_core(child: &tokio::process::Child) -> Result<(), String> {
    // The OS closes our last job handle even on a GUI crash.
    static JOB: OnceLock<Result<OwnedHandle, String>> = OnceLock::new();
    let job = JOB.get_or_init(create_job).as_ref().map_err(Clone::clone)?;
    let process = child.raw_handle().ok_or("Mihomo already exited")?;
    // SAFETY: both handles remain live throughout the synchronous call.
    if unsafe { AssignProcessToJobObject(job.as_raw_handle(), process) } == 0 {
        return Err(format!(
            "Could not supervise Mihomo: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // Tauri links its manifest only into binaries. The library test executable
    // also imports TaskDialogIndirect and needs Common Controls v6 at load time.
    #[link(name = "resource")]
    unsafe extern "C" {}

    #[tokio::test]
    async fn windows_first_run_cannot_enable_tun() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Clash Way 测试");
        let migration = LegacyMigrationState::new(root.clone(), dir.path().into()).unwrap();
        let config = ConfigState::new_with_migration_gate(root.clone(), migration.config_gate());
        let profiles = ProfileState::new(root.clone());
        migration.allow_runtime_initialization().unwrap();
        config
            .patch_controlled_mihomo_config(json!({"tun":{"enable":true}}))
            .unwrap();
        let runtime = profiles.selected_runtime_config(&config).unwrap();
        assert_eq!(runtime["tun"], json!({"enable":false}));
        assert_eq!(runtime["mixed-port"], 7890);
    }

    #[tokio::test]
    async fn windows_real_mihomo_starts_restarts_and_stops() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Clash Way 测试");
        let sidecar =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("bin/mihomo-x86_64-pc-windows-msvc.exe");
        let core = CoreState::for_test(root.clone(), sidecar);
        let profiles = ProfileState::new(root.clone());
        let config = ConfigState::new(root);
        config
            .patch_controlled_mihomo_config(
                json!({"mixed-port":0,"port":0,"socks-port":0,"dns":{"enable":false}}),
            )
            .unwrap();
        profiles
            .start_core_with_selected_profile(&config, &core)
            .await
            .unwrap();
        assert!(core.is_running().await.unwrap());
        assert_eq!(core.runtime_config().unwrap()["tun"]["enable"], false);
        profiles
            .restart_core_with_selected_profile(&config, &core)
            .await
            .unwrap();
        assert!(core.is_running().await.unwrap());
        core.shutdown_operation().await.unwrap();
        assert!(!core.is_running().await.unwrap());
    }
}
