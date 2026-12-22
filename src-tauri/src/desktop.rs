use tauri::{AppHandle, Manager, State, Theme};

#[tauri::command]
pub fn login_item(app: AppHandle, enabled: Option<bool>) -> Result<bool, String> {
    #[cfg(not(windows))]
    let manager = {
        use tauri_plugin_autostart::ManagerExt;
        app.autolaunch()
    };
    #[cfg(windows)]
    let manager = {
        // The plugin passes the raw path to auto-launch. Run values are command
        // lines, so quote the executable even when only its file name has spaces.
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let path = exe.to_str().ok_or("Invalid startup executable path")?;
        auto_launch::AutoLaunch::new(
            &app.package_info().name,
            &format!(r#""{path}""#),
            &[] as &[&str],
        )
    };
    if let Some(enable) = enabled {
        if enable {
            manager.enable()
        } else {
            manager.disable()
        }
        .map_err(|e| e.to_string())?;
    }
    manager.is_enabled().map_err(|e| e.to_string())
}

#[derive(Default)]
pub struct WindowShortcut(std::sync::Mutex<Option<tauri_plugin_global_shortcut::Shortcut>>);

#[tauri::command]
pub fn set_window_shortcut(
    app: AppHandle,
    state: State<'_, WindowShortcut>,
    shortcut: String,
) -> Result<(), String> {
    use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};
    let mut current = state.0.lock().map_err(|_| "shortcut state unavailable")?;
    let next = if shortcut.trim().is_empty() {
        None
    } else {
        if !shortcut.contains('+') {
            return Err("Include a modifier key".into());
        }
        Some(shortcut.parse::<Shortcut>().map_err(|e| e.to_string())?)
    };
    if next == *current {
        return Ok(());
    }
    let manager = app.global_shortcut();
    if let Some(key) = next {
        manager
            .on_shortcut(key, |app, _, event| {
                if event.state == ShortcutState::Pressed {
                    let _ = show_main_window(app.clone());
                }
            })
            .map_err(|e| e.to_string())?;
    }
    if let Some(old) = *current {
        if let Err(error) = manager.unregister(old) {
            if let Some(key) = next {
                let _ = manager.unregister(key);
            }
            return Err(error.to_string());
        }
    }
    *current = next;
    Ok(())
}

fn window(app: &AppHandle, label: &str) -> Result<tauri::WebviewWindow, String> {
    app.get_webview_window(label)
        .ok_or_else(|| format!("window {label} is unavailable"))
}

#[tauri::command]
pub fn set_native_theme(app: AppHandle, theme: String) -> Result<(), String> {
    let theme = match theme.as_str() {
        "light" => Some(Theme::Light),
        "dark" => Some(Theme::Dark),
        "system" => None,
        _ => return Err("invalid appearance".into()),
    };
    app.set_theme(theme);
    Ok(())
}

#[tauri::command]
pub fn show_main_window(app: AppHandle) -> Result<(), String> {
    let main = window(&app, "main")?;
    main.show().map_err(|e| e.to_string())?;
    main.unminimize().map_err(|e| e.to_string())?;
    main.set_focus().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn close_main_window(app: AppHandle) -> Result<(), String> {
    window(&app, "main")?.hide().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn show_floating_window(app: AppHandle) -> Result<(), String> {
    window(&app, "widget")?.show().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn close_floating_window(app: AppHandle) -> Result<(), String> {
    window(&app, "widget")?.hide().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn set_always_on_top(app: AppHandle, always_on_top: bool) -> Result<(), String> {
    window(&app, "main")?
        .set_always_on_top(always_on_top)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn is_always_on_top(app: AppHandle) -> Result<bool, String> {
    window(&app, "main")?
        .is_always_on_top()
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn quit_app(app: AppHandle) {
    let coordinator = app.state::<crate::exit::ExitCoordinator>();
    if let Some(cleanup) = coordinator.start(&app) {
        tauri::async_runtime::spawn(async move {
            app.state::<crate::exit::ExitCoordinator>()
                .run(app.clone(), 0, cleanup)
                .await;
        });
    }
}

#[tauri::command]
pub fn get_runtime_config(
    state: State<'_, crate::core::CoreState>,
) -> Result<serde_json::Value, String> {
    state
        .runtime_config()
        .map(crate::config::public_mihomo_config)
}

#[tauri::command]
pub fn get_runtime_config_str(state: State<'_, crate::core::CoreState>) -> Result<String, String> {
    serde_yaml::to_string(&get_runtime_config(state)?).map_err(|e| e.to_string())
}
