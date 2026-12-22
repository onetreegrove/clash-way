use tauri::{AppHandle, Manager, State, Theme};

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
