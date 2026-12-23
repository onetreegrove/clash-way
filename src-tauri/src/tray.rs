//! Native desktop tray integration.
//!
//! The TUN menu item is deliberately a thin adapter over the same backend
//! transaction used by the renderer. This keeps tray clicks subject to the
//! authorization, DNS, Core restart and rollback rules of the main UI.

#[cfg(target_os = "macos")]
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

use tauri::{
    menu::{CheckMenuItem, Menu, MenuItem},
    Listener, Manager,
};
#[cfg(target_os = "macos")]
use tokio::sync::Mutex;

#[cfg(target_os = "macos")]
use crate::tun::dns::DnsOwnershipState;
#[cfg(target_os = "macos")]
use crate::{config::ConfigState, core::CoreState, profiles::ProfileState, tun::commands};

const TRAY_ID: &str = "main-tray";
const SHOW_WINDOW_ID: &str = "tray.show-window";
const PROXY_ID: &str = "tray.proxy";
const TUN_ID: &str = "tray.tun";
const QUIT_ID: &str = "tray.quit";

/// Creates the desktop tray and wires its TUN action to the transactional
/// backend command. The returned tray handle is owned by Tauri's resource
/// table, so it remains alive for the lifetime of the application.
pub fn setup(app: &mut tauri::App) -> tauri::Result<()> {
    let show_window = MenuItem::with_id(app, SHOW_WINDOW_ID, "Show Window", true, None::<&str>)?;
    let tun_item = CheckMenuItem::with_id(app, TUN_ID, "TUN", true, false, None::<&str>)?;
    let quit = MenuItem::with_id(app, QUIT_ID, "Quit Clash Way", true, None::<&str>)?;
    let proxy_item =
        CheckMenuItem::with_id(app, PROXY_ID, "System Proxy", true, false, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show_window, &proxy_item, &tun_item, &quit])?;
    #[cfg(windows)]
    {
        let item = tun_item.clone();
        app.listen("tun://state-changed", move |event| {
            if let Ok(state) = serde_json::from_str::<serde_json::Value>(event.payload()) {
                let _ = item.set_checked(state["effectiveEnabled"] == true);
                let _ = item.set_enabled(state["transitionPhase"] == "idle");
            }
        });
    }
    let proxy_events = proxy_item.clone();
    app.listen("system-proxy://state-changed", move |event| {
        if let Ok(payload) = serde_json::from_str::<serde_json::Value>(event.payload()) {
            if let Some(enabled) = payload["enabled"].as_bool() {
                let _ = proxy_events.set_checked(enabled);
            }
        }
    });

    #[cfg(target_os = "macos")]
    let tun_item_for_handler = tun_item.clone();
    #[cfg(target_os = "macos")]
    let tun_enabled = Arc::new(AtomicBool::new(false));
    #[cfg(target_os = "macos")]
    let tun_enabled_for_handler = tun_enabled.clone();
    #[cfg(target_os = "macos")]
    let transition_lock = Arc::new(Mutex::new(()));
    #[cfg(target_os = "macos")]
    let transition_lock_for_handler = transition_lock.clone();

    let icon = tauri::image::Image::from_bytes(include_bytes!("../icons/32x32.png"))?;
    let tray = tauri::tray::TrayIconBuilder::with_id(TRAY_ID)
        .icon(icon)
        .icon_as_template(cfg!(target_os = "macos"))
        .menu(&menu);
    #[cfg(windows)]
    let tray = tray
        .show_menu_on_left_click(false)
        .on_tray_icon_event(|tray, event| {
            use tauri::tray::{MouseButton, MouseButtonState, TrayIconEvent};
            if matches!(
                event,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                }
            ) {
                let _ = crate::desktop::show_main_window(tray.app_handle().clone());
            }
        });
    tray.on_menu_event(move |app, event| {
        if event.id() == QUIT_ID {
            crate::desktop::quit_app(app.clone());
            return;
        }
        if event.id() == SHOW_WINDOW_ID {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.show();
                let _ = window.unminimize();
                let _ = window.set_focus();
            }
            return;
        }

        #[cfg(windows)]
        if event.id() == TUN_ID {
            let item = tun_item.clone();
            let app = app.clone();
            let _ = item.set_enabled(false);
            tauri::async_runtime::spawn(async move {
                let checked = crate::windows::tun::toggle_from_tray(&app).await;
                let _ = item.set_checked(checked);
                let _ = item.set_enabled(true);
            });
            return;
        }
        if event.id() == PROXY_ID {
            let item = proxy_item.clone();
            let app = app.clone();
            let _ = item.set_enabled(false);
            tauri::async_runtime::spawn(async move {
                let proxy = app.state::<crate::sys::SystemProxyState>();
                let enable = !proxy.snapshot().await.enabled;
                let _ =
                    crate::sys::trigger_system_proxy(app.clone(), app.state(), app.state(), enable)
                        .await;
                let _ = item.set_checked(proxy.snapshot().await.enabled);
                let _ = item.set_enabled(true);
            });
        }
        #[cfg(target_os = "macos")]
        {
            if event.id() != TUN_ID {
                return;
            }

            // CheckMenuItem toggles visually before dispatching the event on
            // macOS. Keep the committed state separately and derive the next
            // request from it, so a failed transaction can restore the menu.
            let requested = !tun_enabled_for_handler.load(Ordering::Acquire);
            let item = tun_item_for_handler.clone();
            let enabled_state = tun_enabled_for_handler.clone();
            let lock = transition_lock_for_handler.clone();
            let app = app.clone();
            let _ = item.set_enabled(false);

            tauri::async_runtime::spawn(async move {
                let _guard = lock.lock().await;
                let result = {
                    let state = app.state::<commands::TunCommandState>();
                    let dns = app.state::<DnsOwnershipState>();
                    let config = app.state::<ConfigState>();
                    let profiles = app.state::<ProfileState>();
                    let core = app.state::<CoreState>();
                    commands::set_tun_enabled_transaction(
                        &app, &state, &dns, &config, &profiles, &core, requested,
                    )
                    .await
                };

                match result {
                    Ok(snapshot) => {
                        enabled_state.store(snapshot.effective_enabled, Ordering::Release);
                        let _ = item.set_checked(snapshot.effective_enabled);
                    }
                    Err(_) => {
                        let current = enabled_state.load(Ordering::Acquire);
                        let _ = item.set_checked(current);
                    }
                }
                let _ = item.set_enabled(true);
            });
        }
    })
    .build(app)?;

    #[cfg(target_os = "macos")]
    {
        let tun_item_for_event = tun_item.clone();
        let tun_enabled_for_event = tun_enabled.clone();
        app.listen("tun://state-changed", move |event| {
            let Ok(payload) = serde_json::from_str::<serde_json::Value>(event.payload()) else {
                return;
            };
            let Some(effective_enabled) = payload
                .get("effectiveEnabled")
                .and_then(serde_json::Value::as_bool)
            else {
                return;
            };
            tun_enabled_for_event.store(effective_enabled, Ordering::Release);
            let _ = tun_item_for_event.set_checked(effective_enabled);
        });

        let app_handle = app.handle().clone();
        let tun_item_for_initial_state = tun_item;
        let tun_enabled_for_initial_state = tun_enabled;
        tauri::async_runtime::spawn(async move {
            let state = app_handle.state::<commands::TunCommandState>();
            let config = app_handle.state::<ConfigState>();
            let core = app_handle.state::<CoreState>();
            if let Ok(snapshot) = commands::read_tun_state_snapshot(&state, &config, &core).await {
                tun_enabled_for_initial_state.store(snapshot.effective_enabled, Ordering::Release);
                let _ = tun_item_for_initial_state.set_checked(snapshot.effective_enabled);
            }
        });
    }
    Ok(())
}
