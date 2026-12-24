//! Windows TUN remembers only explicit user actions. Prefer the on-demand
//! service, retaining direct TUN for elevated installs without that service.
use super::{
    preferences::{Preferences, Settings, StoredPreferences},
    service, uplink,
};
use crate::{
    config::ConfigState,
    core::{ActiveController, CoreState, DelayedRestartBeginError},
    profiles::ProfileState,
};
use serde_json::{json, Value};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, State};
use tokio::time::{sleep, timeout};
use windows_sys::Win32::{
    NetworkManagement::{
        IpHelper::{ConvertInterfaceAliasToLuid, GetBestInterface, GetIfEntry2, MIB_IF_ROW2},
        Ndis::{IfOperStatusDown, IfOperStatusUp},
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

pub(crate) fn adapter_exists() -> bool {
    adapter().is_some()
}

// After a forced bridge exit IP Helper can retain a down Meta Tunnel row
// indefinitely even though the adapter is absent from Get-NetAdapter.
// Let the driver reclaim it on the next launch. Never delete a device here.
fn blocks_start(row: &MIB_IF_ROW2) -> bool {
    row.OperStatus != IfOperStatusDown
        || !row
            .Description
            .iter()
            .copied()
            .take_while(|c| *c != 0)
            .eq("Meta Tunnel".encode_utf16())
}

pub(super) fn routed() -> bool {
    let Some(row) = adapter() else { return false };
    let mut index = 0;
    // Route lookup only. No packets are sent to this documentation address.
    let destination = u32::from_ne_bytes([203, 0, 113, 254]);
    // SAFETY: index is valid for the duration of the call.
    row.OperStatus == IfOperStatusUp
        && unsafe { GetBestInterface(destination, &mut index) } == 0
        && index == row.InterfaceIndex
}

pub(crate) enum Session {
    Elevated(Settings),
    Service(service::Bridge),
}

pub(crate) fn desired(profiles: &ProfileState) -> bool {
    profiles
        .windows_tun
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_some()
}

fn replace(profiles: &ProfileState, next: Option<Session>) -> bool {
    std::mem::replace(
        &mut *profiles
            .windows_tun
            .lock()
            .unwrap_or_else(|e| e.into_inner()),
        next,
    )
    .is_some()
}

pub(crate) fn apply(runtime: &mut Value, session: Option<&Session>) -> Result<(), String> {
    if let Some(fields) = runtime.as_object_mut() {
        fields.remove(service::BRIDGE);
    }
    if let Some(listeners) = runtime.get_mut("listeners").and_then(Value::as_array_mut) {
        listeners.retain(|entry| {
            !entry["type"]
                .as_str()
                .is_some_and(|kind| kind.eq_ignore_ascii_case("tun"))
        });
    }
    runtime["tun"] = json!({"enable":false});
    let Some(session) = session else {
        return Ok(());
    };
    if runtime["dns"]["enable"] != true {
        return Err("Enable Mihomo DNS before using Windows TUN.".into());
    }
    let settings = match session {
        Session::Service(bridge) => return bridge.apply(runtime),
        Session::Elevated(settings) => settings,
    };
    runtime["tun"] = json!({
        "enable":true, "device":DEVICE, "stack":settings.stack, "mtu":settings.mtu,
        "auto-route":true, "auto-detect-interface":true, "strict-route":settings.strict_route,
        "dns-hijack":if settings.dns_hijack {vec!["any:53"]}else{vec![]},
        "route-exclude-address":settings.route_exclude_address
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

fn snapshot(profiles: &ProfileState, running: bool) -> Value {
    let installed = service::available();
    let outdated = installed && service::outdated();
    let active = desired(profiles);
    let (settings, damaged, error) = match Preferences::inspect(profiles) {
        Ok(StoredPreferences::Valid(prefs)) => (Some(prefs.settings), false, Value::Null),
        Ok(StoredPreferences::Damaged(_)) => (None, true, Value::Null),
        Err(message) => (
            None,
            false,
            json!({"code":"windowsTunRead","message":message,"rollbackStatus":"notAttempted","uncertain":false}),
        ),
    };
    json!({
        "serviceInstalled":installed,"serviceOutdated":outdated,
        "windowsSettings":settings,"windowsSettingsDamaged":damaged,
        "desiredEnabled":active, "effectiveEnabled":active && running && routed(),
        "authorizationState":if !outdated && (installed || elevated()) {"authorized"} else {"notAuthorized"},
        "transitionPhase":"idle", "lastError":error
    })
}

pub(crate) fn clear(app: &AppHandle, profiles: &ProfileState) {
    if replace(profiles, None) {
        if let Ok(mut prefs) = Preferences::read(profiles) {
            prefs.enabled = false;
            if let Err(error) = prefs.save(profiles) {
                log::warn!("Could not clear Windows TUN preference: {error}");
            }
        }
        let _ = app.emit("tun://state-changed", snapshot(profiles, false));
    }
}

#[tauri::command]
pub async fn get_tun_state(
    profiles: State<'_, ProfileState>,
    core: State<'_, CoreState>,
) -> Result<Value, String> {
    let _guard = profiles.lock_mutations().await;
    Ok(snapshot(&profiles, core.is_running().await?))
}

enum Request {
    Toggle(bool),
    Repair,
    Settings(Settings),
    Restore,
    Rebind,
}

async fn change(
    profiles: &ProfileState,
    config: &ConfigState,
    core: &CoreState,
    request: Request,
) -> Result<(), String> {
    if core.is_closing() {
        return Err("Clash Way is closing".into());
    }
    profiles.recover_pending_transaction(config)?;
    let current = desired(profiles);
    let mut prefs = match Preferences::inspect(profiles)? {
        StoredPreferences::Damaged(bytes) => match request {
            Request::Restore => return Ok(()),
            Request::Repair | Request::Toggle(false) => {
                Preferences::backup_damaged(profiles, &bytes)?;
                Preferences::default()
            }
            _ => return Err("Repair the damaged Windows TUN settings first.".into()),
        },
        StoredPreferences::Valid(_) if matches!(request, Request::Repair) => {
            return Err("Windows TUN settings are already valid. Reload before retrying.".into());
        }
        StoredPreferences::Valid(prefs) => prefs,
    };
    let persist = matches!(
        request,
        Request::Toggle(_) | Request::Settings(_) | Request::Repair
    );
    let enable = match request {
        Request::Repair => {
            if !current {
                return prefs.save(profiles);
            }
            false
        }
        Request::Settings(settings) => {
            settings.validate()?;
            prefs.settings = settings;
            if !current {
                return prefs.save(profiles);
            }
            true
        }
        Request::Restore => {
            if current || !prefs.enabled {
                return Ok(());
            }
            true
        }
        Request::Rebind => {
            if !current {
                return Ok(());
            }
            true
        }
        Request::Toggle(value) => {
            if current == value {
                prefs.enabled = value;
                return prefs.save(profiles);
            }
            value
        }
    };
    prefs.enabled = enable;
    if enable && (service::outdated() || (!service::available() && !elevated())) {
        return Err("Install or upgrade the TUN service in the Windows TUN settings.".into());
    }
    if !core.is_running().await? {
        if enable {
            return Err("Start Mihomo before enabling Windows TUN.".into());
        }
        replace(profiles, None);
        return prefs.save(profiles);
    }
    if enable && !current && (service::running() || adapter().as_ref().is_some_and(blocks_start)) {
        return Err(
            "The ClashWay adapter is already in use. Close the other session and retry.".into(),
        );
    }
    let previous = core.runtime_config()?;
    let mut next = previous.clone();
    service::restore(&mut next);
    let session = if !enable {
        None
    } else if service::available() {
        Some(Session::Service(service::Bridge::new(
            &next,
            prefs.settings.clone(),
        )?))
    } else {
        Some(Session::Elevated(prefs.settings.clone()))
    };
    apply(&mut next, session.as_ref())?;
    let transaction = core
        .begin_delayed_restart_transaction(next, previous)
        .await
        .map_err(|error| match error {
            DelayedRestartBeginError::Restored { message, .. } => message,
            DelayedRestartBeginError::Uncertain { message, .. } => format!(
                "Windows TUN recovery failed. Check Mihomo and the network adapter. {message}"
            ),
        })?;
    if persist {
        if let Err(error) = prefs.save(profiles) {
            if let Err(rollback) = core.rollback_delayed_restart_transaction(transaction).await {
                return Err(format!(
                    "{error}. Failed to restore previous TUN configuration: {}",
                    rollback.message
                ));
            }
            return Err(error);
        }
    }
    replace(profiles, session);
    core.commit_delayed_restart_transaction(transaction);
    Ok(())
}

// All callers hold the same profile mutation lock, including recovery and the
// network watcher. Only publish a checked item after the route is effective.
async fn transition(
    app: &AppHandle,
    profiles: &ProfileState,
    config: &ConfigState,
    core: &CoreState,
    request: Request,
) -> Result<Value, String> {
    let mut pending = snapshot(profiles, core.is_running().await?);
    pending["transitionPhase"] = json!(match request {
        Request::Toggle(true) => "enabling",
        Request::Toggle(false) => "disabling",
        Request::Restore => "recoveringStartup",
        _ => "applyingSettings",
    });
    let _ = app.emit("tun://state-changed", pending);
    let result = change(profiles, config, core, request).await;
    let mut state = snapshot(profiles, core.is_running().await.unwrap_or(false));
    if let Err(error) = &result {
        state["lastError"] = json!({"code":"windowsTun","message":error,"rollbackStatus":"notAttempted","uncertain":false});
    }
    let _ = app.emit("tun://state-changed", &state);
    result.map(|_| state)
}

// The caller already holds the profile mutation lock. Do not leave a remembered
// startup request behind if the last subscription is removed after a failed restore.
pub(crate) async fn disable_for_empty_profile(
    app: &AppHandle,
    profiles: &ProfileState,
    config: &ConfigState,
    core: &CoreState,
) -> Result<(), String> {
    if desired(profiles)
        || matches!(Preferences::inspect(profiles)?, StoredPreferences::Valid(prefs) if prefs.enabled)
    {
        transition(app, profiles, config, core, Request::Toggle(false)).await?;
    }
    Ok(())
}

pub(super) async fn recover(
    app: &AppHandle,
    profiles: &ProfileState,
    config: &ConfigState,
    core: &CoreState,
) -> Result<(), String> {
    if !profiles
        .windows_recovered
        .swap(true, std::sync::atomic::Ordering::AcqRel)
    {
        transition(app, profiles, config, core, Request::Restore).await?;
    }
    Ok(())
}

async fn command(app: &AppHandle, request: Option<Request>) -> Result<Value, String> {
    let profiles = app.state::<ProfileState>();
    let _guard = profiles.lock_mutations().await;
    let request = request.unwrap_or_else(|| Request::Toggle(!desired(&profiles)));
    transition(
        app,
        &profiles,
        &app.state::<ConfigState>(),
        &app.state::<CoreState>(),
        request,
    )
    .await
}

pub(crate) async fn toggle_from_tray(app: &AppHandle) -> bool {
    if let Err(error) = command(app, None).await {
        log::warn!("Windows tray TUN: {error}");
        let _ = crate::desktop::show_main_window(app.clone());
    }
    desired(&app.state::<ProfileState>()) && routed()
}

fn bound(profiles: &ProfileState) -> Option<uplink::Uplink> {
    let session = profiles
        .windows_tun
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match session.as_ref()? {
        Session::Service(bridge) => Some(bridge.interface.clone()),
        Session::Elevated(_) => None,
    }
}

pub(crate) fn watch(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let profiles = app.state::<ProfileState>();
        let core = app.state::<CoreState>();
        let mut signal = uplink::Change::default();
        while !core.is_closing() {
            sleep(Duration::from_secs(3)).await;
            let Some(old) = bound(&profiles) else {
                signal = uplink::Change::default();
                continue;
            };
            if !signal.stable(&old, uplink::current()) {
                continue;
            }
            signal = uplink::Change::default();
            let failed = {
                let _guard = profiles.lock_mutations().await;
                if bound(&profiles) != Some(old.clone())
                    || uplink::current().is_none_or(|now| now == old)
                    || core.is_closing()
                {
                    continue;
                }
                transition(
                    &app,
                    &profiles,
                    &app.state::<ConfigState>(),
                    &core,
                    Request::Rebind,
                )
                .await
                .is_err()
            };
            if failed {
                sleep(Duration::from_secs(30)).await;
            }
        }
    });
}

#[tauri::command]
pub async fn manage_windows_tun_service(
    window: tauri::WebviewWindow,
    app: AppHandle,
    profiles: State<'_, ProfileState>,
    install: bool,
) -> Result<Value, String> {
    if window.label() != "main" {
        return Err("Windows TUN requires the main window".into());
    }
    let _guard = profiles.lock_mutations().await;
    if desired(&profiles) || service::running() {
        return Err("Disable TUN before changing the Windows service.".into());
    }
    service::manage(install).await?;
    if !install {
        if let StoredPreferences::Valid(mut prefs) = Preferences::inspect(&profiles)? {
            prefs.enabled = false;
            prefs.save(&profiles)?;
        }
    }
    let state = snapshot(&profiles, false);
    let _ = app.emit("tun://state-changed", &state);
    Ok(state)
}

#[tauri::command]
pub async fn set_tun_enabled(
    window: tauri::WebviewWindow,
    app: AppHandle,
    enable: bool,
) -> Result<Value, String> {
    if window.label() != "main" {
        return Err("Windows TUN requires the main window".into());
    }
    command(&app, Some(Request::Toggle(enable))).await
}

#[tauri::command]
pub async fn repair_windows_tun_settings(
    window: tauri::WebviewWindow,
    app: AppHandle,
) -> Result<Value, String> {
    if window.label() != "main" {
        return Err("Windows TUN requires the main window".into());
    }
    command(&app, Some(Request::Repair)).await
}

#[tauri::command]
pub async fn apply_windows_tun_settings(
    window: tauri::WebviewWindow,
    app: AppHandle,
    settings: Settings,
) -> Result<Value, String> {
    if window.label() != "main" {
        return Err("Windows TUN requires the main window".into());
    }
    command(&app, Some(Request::Settings(settings))).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn only_a_down_meta_tunnel_can_be_reclaimed_after_a_crash() {
        let mut row = MIB_IF_ROW2 {
            OperStatus: IfOperStatusDown,
            ..Default::default()
        };
        assert!(blocks_start(&row));
        for (field, unit) in row.Description.iter_mut().zip("Meta Tunnel".encode_utf16()) {
            *field = unit;
        }
        assert!(!blocks_start(&row));
        row.OperStatus = IfOperStatusUp;
        assert!(blocks_start(&row));
    }

    #[test]
    fn only_session_can_request_the_managed_adapter() {
        let mut runtime = json!({"x-clash-way-bridge":{"dnsPort":53},"tun":{"enable":true,"device":"foreign"},
            "listeners":[{"type":"tun"},{"type":"http"}]});
        apply(&mut runtime, None).unwrap();
        assert_eq!(runtime["tun"], json!({"enable":false}));
        assert!(runtime.get(service::BRIDGE).is_none());
        assert_eq!(runtime["listeners"], json!([{"type":"http"}]));
        assert!(apply(&mut runtime, Some(&Session::Elevated(Settings::default()))).is_err());
        runtime["dns"] = json!({"enable":true});
        apply(&mut runtime, Some(&Session::Elevated(Settings::default()))).unwrap();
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
        let use_service = std::env::var_os("CW_TEST_SERVICE").is_some();
        assert_eq!(service::available(), use_service);
        config
            .patch_controlled_mihomo_config(
                json!({"mixed-port":if use_service {31965}else{0},"port":0,"socks-port":0}),
            )
            .unwrap();
        profiles
            .start_core_with_selected_profile(&config, &core)
            .await
            .unwrap();
        let settings = Settings {
            mtu: 1400,
            route_exclude_address: vec!["192.0.2.0/24".into()],
            ..Default::default()
        };
        change(
            &profiles,
            &config,
            &core,
            Request::Settings(settings.clone()),
        )
        .await
        .unwrap();
        assert!(!Preferences::read(&profiles).unwrap().enabled);
        change(&profiles, &config, &core, Request::Toggle(true))
            .await
            .unwrap();
        assert!(routed());
        let active = profiles.selected_runtime_config(&config).unwrap();
        assert_eq!(active["tun"]["enable"], !use_service);
        assert_eq!(active.get(service::BRIDGE).is_some(), use_service);
        assert_eq!(service::running(), use_service);
        if use_service {
            assert!(active["dns"]["listen"]
                .as_str()
                .unwrap()
                .starts_with("127.0.0.1:"));
            assert_eq!(
                active["interface-name"],
                core.runtime_config().unwrap()["interface-name"]
            );
        }
        let stored = Preferences::read(&profiles).unwrap();
        assert!(stored.enabled);
        assert_eq!(stored.settings, settings);
        if use_service {
            // Exercise the watcher's transaction without changing host routes.
            let before = bound(&profiles).unwrap();
            assert_eq!(uplink::current(), Some(before.clone()));
            change(&profiles, &config, &core, Request::Rebind)
                .await
                .unwrap();
            assert_eq!(bound(&profiles), Some(before));
            assert!(routed());
        }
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
        // Simulate a new application session. The profile alone keeps TUN off;
        // only the recovery command reads the separate preference.
        core.shutdown_operation().await.unwrap();
        let profiles = ProfileState::new(root.clone());
        profiles
            .start_core_with_selected_profile(&config, &core)
            .await
            .unwrap();
        change(&profiles, &config, &core, Request::Restore)
            .await
            .unwrap();
        assert!(routed());
        change(&profiles, &config, &core, Request::Toggle(false))
            .await
            .unwrap();
        assert!(!Preferences::read(&profiles).unwrap().enabled);
        assert!(!routed());
        assert!(!service::running());
        assert!(core
            .runtime_config()
            .unwrap()
            .get(service::BRIDGE)
            .is_none());
        assert_eq!(core.runtime_config().unwrap()["tun"]["enable"], false);
        assert!(core.is_running().await.unwrap());
        change(&profiles, &config, &core, Request::Toggle(true))
            .await
            .unwrap();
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
