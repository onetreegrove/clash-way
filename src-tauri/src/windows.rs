//! Windows always owns the direct Mihomo child, including elevated sessions.
mod preferences;
pub(crate) mod service;
pub(crate) mod tun;
pub(crate) mod update;
mod uplink;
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

const SHA256: &str = "c9fd94ddd922bbf0151d046f3b3db4f4be02da9f8bfc32cf288acde0cd507f27";

// Mihomo can serve /version even when another process owns the mixed port.
// A successful TCP connect alone would accept that other process as our proxy.
fn listener_owner(port: u16) -> Result<Option<u32>, String> {
    use windows_sys::Win32::{
        Foundation::ERROR_INSUFFICIENT_BUFFER,
        NetworkManagement::IpHelper::{
            GetExtendedTcpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_OWNER_PID,
            TCP_TABLE_OWNER_PID_LISTENER,
        },
        Networking::WinSock::{AF_INET, AF_INET6},
    };
    for family in [AF_INET, AF_INET6] {
        let mut table = vec![0u32; 1024];
        let mut bytes = (table.len() * size_of::<u32>()) as u32;
        // Retry when the listener count changes between sizing and reading.
        for _ in 0..4 {
            // SAFETY: the DWORD-aligned buffer contains at least 'bytes' writable bytes.
            let status = unsafe {
                GetExtendedTcpTable(
                    table.as_mut_ptr().cast(),
                    &mut bytes,
                    0,
                    family.into(),
                    TCP_TABLE_OWNER_PID_LISTENER,
                    0,
                )
            };
            if status == ERROR_INSUFFICIENT_BUFFER {
                table.resize((bytes as usize).div_ceil(4), 0);
                continue;
            }
            if status != 0 {
                return Err(format!(
                    "Cannot check TCP port {port}: {}",
                    std::io::Error::from_raw_os_error(status as i32)
                ));
            }
            let count = table[0] as usize;
            let row_size = if family == AF_INET {
                size_of::<MIB_TCPROW_OWNER_PID>()
            } else {
                size_of::<MIB_TCP6ROW_OWNER_PID>()
            };
            for row in table[1..].chunks_exact(row_size / 4).take(count) {
                // SAFETY: each full row has the size of the IP Helper structure
                // for this address family. Both contain only integer fields.
                let (addr_matches, local_port, owner) = unsafe {
                    if family == AF_INET {
                        let r = row.as_ptr().cast::<MIB_TCPROW_OWNER_PID>().read_unaligned();
                        (
                            matches!(r.dwLocalAddr.to_ne_bytes(), [127, 0, 0, 1] | [0, 0, 0, 0]),
                            r.dwLocalPort,
                            r.dwOwningPid,
                        )
                    } else {
                        let r = row
                            .as_ptr()
                            .cast::<MIB_TCP6ROW_OWNER_PID>()
                            .read_unaligned();
                        (r.ucLocalAddr == [0; 16], r.dwLocalPort, r.dwOwningPid)
                    }
                };
                if addr_matches && u16::from_be(local_port as u16) == port {
                    return Ok(Some(owner));
                }
            }
            break;
        }
    }
    Ok(None)
}

pub(crate) async fn check_listener(pid: u32, port: u16) -> Result<(), String> {
    // The controller may start responding just before the proxy begins listening.
    // Retry an absent listener only. A different owner is a real conflict.
    for attempt in 0..=20 {
        match listener_owner(port)? {
            Some(owner) if owner == pid => return Ok(()),
            Some(_) => return Err(format!("Mixed port {port} is occupied by another process. Change the port or close the other application.")),
            None if attempt < 20 => tokio::time::sleep(std::time::Duration::from_millis(50)).await,
            None => break,
        }
    }
    Err(format!(
        "Mihomo is not listening on mixed port {port}. Check the port and restart the core."
    ))
}

fn verified_sidecar() -> Result<PathBuf, String> {
    let path = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .with_file_name("mihomo.exe");
    let metadata = fs::symlink_metadata(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !metadata.is_file() || metadata.len() != 61_241_856 {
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
    app: AppHandle,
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
        .await?;
    tun::recover(&app, &profiles, &config, &core).await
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
    async fn listener_must_belong_to_the_expected_process() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        check_listener(std::process::id(), port).await.unwrap();
        let error = check_listener(0, port).await.unwrap_err();
        assert!(error.contains(&port.to_string()));
        assert!(error.contains("occupied"));
    }

    #[tokio::test]
    async fn occupied_mixed_port_cannot_publish_a_running_core() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let core = CoreState::for_test(
            root.clone(),
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("bin/mihomo-x86_64-pc-windows-msvc.exe"),
        );
        let profiles = ProfileState::new(root.clone());
        let config = ConfigState::new(root);
        config
            .patch_controlled_mihomo_config(
                json!({"mixed-port":port,"port":0,"socks-port":0,"dns":{"enable":false}}),
            )
            .unwrap();
        let err = profiles
            .start_core_with_selected_profile(&config, &core)
            .await
            .unwrap_err();
        assert!(err.contains(&port.to_string()));
        assert!(!core.is_running().await.unwrap());
        drop(listener);
        profiles
            .start_core_with_selected_profile(&config, &core)
            .await
            .unwrap();
        assert!(core.is_running().await.unwrap());
        core.shutdown_operation().await.unwrap();
    }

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
