mod core;
mod server;
pub mod sub;
mod sys;

use server::pac::PacState;
use std::sync::atomic::Ordering;

#[tauri::command]
fn get_pac_port(state: tauri::State<'_, PacState>) -> u16 {
    state.pac_port.load(Ordering::Relaxed)
}

#[tauri::command]
fn update_socks_port(state: tauri::State<'_, PacState>, port: u16) {
    state.socks_port.store(port, Ordering::Relaxed);
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let pac_state = PacState {
        pac_port: std::sync::Arc::new(std::sync::atomic::AtomicU16::new(0)),
        socks_port: std::sync::Arc::new(std::sync::atomic::AtomicU16::new(7890)),
    };

    tauri::Builder::default()
        .plugin(tauri_plugin_shell::init())
        .manage(pac_state.clone())
        .invoke_handler(tauri::generate_handler![
            sys::set_widget_mouse_passthrough,
            sys::set_system_proxy_command,
            sys::set_auto_proxy_command,
            get_pac_port,
            update_socks_port,
            core::start_core_command,
            core::elevate_core_command
        ])
        .setup(move |app| {
            if cfg!(debug_assertions) {
                app.handle().plugin(
                    tauri_plugin_log::Builder::default()
                        .level(log::LevelFilter::Info)
                        .build(),
                )?;
            }
            sys::setup_floating_window(app.handle());

            if let Err(e) = core::start_mihomo_core(app.handle()) {
                log::error!("Failed to auto-start Mihomo core sidecar: {}", e);
            }

            let state_clone = pac_state.clone();
            tauri::async_runtime::spawn(async move {
                let pac_port = match server::pac::start_pac_server(12345, state_clone.clone()).await
                {
                    Ok(port) => port,
                    Err(e) => {
                        log::warn!(
                            "Port 12345 is blocked: {}. Trying dynamic port allocation...",
                            e
                        );
                        match server::pac::start_pac_server(0, state_clone).await {
                            Ok(port) => port,
                            Err(err) => {
                                log::error!("Failed to start PAC server on dynamic port: {}", err);
                                return;
                            }
                        }
                    }
                };
                log::info!("PAC HTTP server successfully started on port: {}", pac_port);
            });

            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
