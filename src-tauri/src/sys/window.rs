use tauri::{AppHandle, Manager};

#[cfg(target_os = "macos")]
use cocoa::appkit::{NSWindow, NSWindowCollectionBehavior};
#[cfg(target_os = "macos")]
use cocoa::base::id;
#[cfg(target_os = "macos")]
use cocoa::foundation::NSInteger;

const WIDGET_LABEL: &str = "widget";

// macOS constant for floating window level (kCGFloatingWindowLevelKey)
#[cfg(target_os = "macos")]
#[allow(non_upper_case_globals)]
const NSFloatingWindowLevel: NSInteger = 3;

#[cfg(target_os = "macos")]
pub fn setup_floating_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(WIDGET_LABEL) {
        let w = window.clone();
        let _ = window.run_on_main_thread(move || {
            if let Ok(ns_window) = w.ns_window() {
                let ns_window_ptr = ns_window as id;
                if !ns_window_ptr.is_null() {
                    unsafe {
                        // 设置窗口层级为置顶浮动层
                        ns_window_ptr.setLevel_(NSFloatingWindowLevel);
                        // 设置窗口跨 Space 显示，忽略窗口循环，固定在桌面上
                        ns_window_ptr.setCollectionBehavior_(
                            NSWindowCollectionBehavior::NSWindowCollectionBehaviorCanJoinAllSpaces
                                | NSWindowCollectionBehavior::NSWindowCollectionBehaviorIgnoresCycle
                                | NSWindowCollectionBehavior::NSWindowCollectionBehaviorStationary,
                        );
                    }
                } else {
                    log::warn!("setup_floating_window: NSWindow pointer is null");
                }
            } else {
                log::error!("setup_floating_window: Failed to get NSWindow");
            }
        });
    } else {
        log::warn!("setup_floating_window: 'widget' window not found");
    }
}

#[tauri::command]
pub fn set_widget_mouse_passthrough(app: AppHandle, ignore: bool) -> Result<(), String> {
    app.get_webview_window(WIDGET_LABEL)
        .ok_or_else(|| "Widget window not found".to_string())?
        .set_ignore_cursor_events(ignore)
        .map_err(|e| e.to_string())
}
