//! Windows TUN is an explicit, in-memory opt-in for one elevated app session.
//! The direct child remains in our kill-on-close Job even when TUN is active.
use crate::{
    config::ConfigState,
    core::{ActiveController, CoreState, DelayedRestartBeginError},
    profiles::ProfileState,
};
use serde_json::{json, Value};
use std::{sync::atomic::Ordering, time::Duration};
use tauri::{AppHandle, Emitter, State};
use tokio::time::{sleep, timeout};
use windows_sys::Win32::{
    NetworkManagement::{
        IpHelper::{ConvertInterfaceAliasToLuid, GetBestInterface, GetIfEntry2, MIB_IF_ROW2},
        Ndis::IfOperStatusUp,
    },
    UI::Shell::IsUserAnAdmin,
};

const DEVICE: &str = "ClashWay";

pub(crate) fn elevated() -> bool {
    // SAFETY: reads the calling thread's effective token without taking ownership.
    unsafe { IsUserAnAdmin() != 0 }
}

fn adapter() -> Option<MIB_IF_ROW2> {
    let name: Vec<_> = DEVICE.encode_utf16().chain([0]).collect();
    let mut row = MIB_IF_ROW2::default();
    // SAFETY: name is NUL-terminated and both outputs remain writable throughout.
    unsafe {
        if ConvertInterfaceAliasToLuid(name.as_ptr(), &mut row.InterfaceLuid) != 0
            || GetIfEntry2(&mut row) != 0
        {
            return None;
        }
    }
    Some(row)
}

fn routed() -> bool {
    let Some(row) = adapter() else { return false };
    let mut index = 0;
    // Route lookup only. No packets are sent to this documentation address.
    let destination = u32::from_ne_bytes([203, 0, 113, 254]);
    // SAFETY: index is valid for the duration of the call.
    row.OperStatus == IfOperStatusUp
        && unsafe { GetBestInterface(destination, &mut index) } == 0
        && index == row.InterfaceIndex
}

pub(crate) fn apply(runtime: &mut Value, enabled: bool) -> Result<(), String> {
    if let Some(listeners) = runtime.get_mut("listeners").and_then(Value::as_array_mut) {
        listeners.retain(|entry| {
            !entry["type"]
                .as_str()
                .is_some_and(|kind| kind.eq_ignore_ascii_case("tun"))
        });
    }
    runtime["tun"] = json!({"enable":false});
    if !enabled {
        return Ok(());
    }
    if runtime["dns"]["enable"] != true {
        return Err("Enable Mihomo DNS before using Windows TUN.".into());
    }
    runtime["tun"] = json!({
        "enable":true, "device":DEVICE, "stack":"mixed", "mtu":1500,
        "auto-route":true, "auto-detect-interface":true, "strict-route":false,
        "dns-hijack":["any:53"]
    });
    // Never take over a test host's default route or DNS.
    #[cfg(test)]
    {
        runtime["ipv6"] = json!(false);
        runtime["tun"]["route-address"] = json!(["203.0.113.254/32"]);
        runtime["tun"]["inet6-address"] = json!([]);
        runtime["tun"]["dns-hijack"] = json!([]);
    }
    Ok(())
}

pub(crate) async fn verify(port: u16, secret: Option<&str>) -> Result<(), String> {
    let secret = secret.ok_or("Missing Windows TUN controller credentials")?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(1))
        .build()
        .map_err(|e| e.to_string())?;
    let url = format!("http://127.0.0.1:{port}/configs");
    // Mihomo may serve /version before Wintun's driver installation succeeds.
    timeout(Duration::from_secs(40), async {
        loop {
            if routed() {
                if let Ok(response) = client.get(&url).bearer_auth(secret).send().await {
                    if let Ok(body) = response.json::<Value>().await {
                        if body["tun"]["enable"] == true && body["tun"]["device"] == DEVICE {
                            return;
                        }
                    }
                }
            }
            sleep(Duration::from_millis(250)).await;
        }
    }).await.map_err(|_| "Windows TUN did not acquire its adapter and route. Check other VPNs and driver permissions.".to_string())
}

pub(crate) async fn close_adapter(controller: &ActiveController) {
    // Let Mihomo release Wintun before killing the process. A forced exit can
    // leave the driver busy for several seconds on the next activation.
    let Some(secret) = controller.secret.as_deref() else {
        return;
    };
    if let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()
    {
        let _ = client
            .patch(format!("{}/configs", controller.url))
            .bearer_auth(secret)
            .json(&json!({"tun":{"enable":false}}))
            .send()
            .await;
    }
}

fn snapshot(desired: bool, running: bool) -> Value {
    json!({
        "desiredEnabled":desired, "effectiveEnabled":desired && running && routed(),
        "authorizationState":if elevated() {"authorized"} else {"notAuthorized"},
        "transitionPhase":"idle", "lastError":null
    })
}

pub(crate) fn clear(app: &AppHandle, profiles: &ProfileState) {
    if profiles.windows_tun.swap(false, Ordering::AcqRel) {
        let _ = app.emit("tun://state-changed", snapshot(false, false));
    }
}

#[tauri::command]
pub async fn get_tun_state(
    profiles: State<'_, ProfileState>,
    core: State<'_, CoreState>,
) -> Result<Value, String> {
    let _guard = profiles.lock_mutations().await;
    Ok(snapshot(
        profiles.windows_tun.load(Ordering::Acquire),
        core.is_running().await?,
    ))
}

async fn change(
    profiles: &ProfileState,
    config: &ConfigState,
    core: &CoreState,
    enable: bool,
) -> Result<(), String> {
    profiles.recover_pending_transaction(config)?;
    let current = profiles.windows_tun.load(Ordering::Acquire);
    if enable && !elevated() {
        return Err("Quit Clash Way from the tray and run it as administrator.".into());
    }
    if !core.is_running().await? {
        if enable {
            return Err("Start Mihomo before enabling Windows TUN.".into());
        }
        profiles.windows_tun.store(false, Ordering::Release);
        return Ok(());
    }
    if current == enable {
        return Ok(());
    }
    if enable && adapter().is_some() {
        return Err(
            "The ClashWay adapter is already in use. Close the other session and retry.".into(),
        );
    }
    let previous = core.runtime_config()?;
    let mut next = previous.clone();
    apply(&mut next, enable)?;
    let transaction = core
        .begin_delayed_restart_transaction(next, previous)
        .await
        .map_err(|error| match error {
            DelayedRestartBeginError::Restored { message, .. } => message,
            DelayedRestartBeginError::Uncertain { message, .. } => format!(
                "Windows TUN recovery failed. Check Mihomo and the network adapter. {message}"
            ),
        })?;
    profiles.windows_tun.store(enable, Ordering::Release);
    core.commit_delayed_restart_transaction(transaction);
    Ok(())
}

#[tauri::command]
pub async fn set_tun_enabled(
    window: tauri::WebviewWindow,
    app: AppHandle,
    profiles: State<'_, ProfileState>,
    config: State<'_, ConfigState>,
    core: State<'_, CoreState>,
    enable: bool,
) -> Result<Value, String> {
    if window.label() != "main" {
        return Err("Windows TUN requires the main window".into());
    }
    let _guard = profiles.lock_mutations().await;
    let mut pending = snapshot(
        profiles.windows_tun.load(Ordering::Acquire),
        core.is_running().await?,
    );
    pending["transitionPhase"] = json!(if enable { "enabling" } else { "disabling" });
    let _ = app.emit("tun://state-changed", pending);
    let result = change(&profiles, &config, &core, enable).await;
    let state = snapshot(
        profiles.windows_tun.load(Ordering::Acquire),
        core.is_running().await.unwrap_or(false),
    );
    let _ = app.emit("tun://state-changed", &state);
    result.map(|_| state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn only_session_can_request_the_managed_adapter() {
        let mut runtime = json!({"tun":{"enable":true,"device":"foreign"},
            "listeners":[{"type":"tun"},{"type":"http"}]});
        apply(&mut runtime, false).unwrap();
        assert_eq!(runtime["tun"], json!({"enable":false}));
        assert_eq!(runtime["listeners"], json!([{"type":"http"}]));
        assert!(apply(&mut runtime, true).is_err());
        runtime["dns"] = json!({"enable":true});
        apply(&mut runtime, true).unwrap();
        assert_eq!(runtime["tun"]["device"], DEVICE);
        assert_eq!(runtime["tun"]["route-address"], json!(["203.0.113.254/32"]));
    }

    #[tokio::test]
    #[ignore = "disposable elevated Windows runner only, installs a virtual adapter"]
    async fn windows_tun_roundtrip() {
        assert!(elevated());
        assert!(adapter().is_none());
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let core = CoreState::for_test(
            root.clone(),
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("bin/mihomo-x86_64-pc-windows-msvc.exe"),
        );
        let profiles = ProfileState::new(root.clone());
        let config = ConfigState::new(root.clone());
        config
            .patch_controlled_mihomo_config(json!({"mixed-port":0,"port":0,"socks-port":0}))
            .unwrap();
        profiles
            .start_core_with_selected_profile(&config, &core)
            .await
            .unwrap();
        change(&profiles, &config, &core, true).await.unwrap();
        assert!(routed());
        assert_eq!(
            profiles.selected_runtime_config(&config).unwrap()["tun"]["enable"],
            true
        );
        let controller = core.active_controller().await.unwrap();
        let response = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .get(format!("{}/configs", controller.url))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 401);
        assert!(!core
            .runtime_config()
            .unwrap()
            .to_string()
            .contains(controller.secret.as_deref().unwrap()));
        change(&profiles, &config, &core, false).await.unwrap();
        assert!(!routed());
        assert_eq!(core.runtime_config().unwrap()["tun"]["enable"], false);
        assert!(core.is_running().await.unwrap());
        change(&profiles, &config, &core, true).await.unwrap();
        assert!(routed());
        core.shutdown_operation().await.unwrap();
        assert_eq!(
            ProfileState::new(root)
                .selected_runtime_config(&config)
                .unwrap()["tun"]["enable"],
            false
        );
        for _ in 0..40 {
            if adapter().is_none() {
                return;
            }
            sleep(Duration::from_millis(250)).await;
        }
        panic!("Windows TUN adapter survived shutdown");
    }
}
