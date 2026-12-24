mod app_info;
mod config;
mod controller;
mod controller_streams;
mod core;
mod desktop;
mod exit;
mod migration;
mod network;
mod override_js;
#[cfg(target_os = "macos")]
mod power;
mod profiles;
mod server;
pub mod sub;
mod substore;
mod sys;
mod tray;
#[allow(dead_code)] // Task 1 protocol is wired into CoreState by the next TUN task.
#[cfg(target_os = "macos")]
mod tun;
#[cfg(target_os = "macos")]
mod update;
#[cfg(windows)]
mod windows;

use std::path::PathBuf;
use tauri::Manager;

#[cfg(target_os = "macos")]
pub fn run_internal_mode() -> Option<i32> {
    use tun::{
        entry::{validate_euid, ProcessRole},
        lifecycle::InternalMode,
    };

    let mode = match tun::lifecycle::parse_internal_mode(std::env::args_os()) {
        Ok(mode) => mode,
        Err(error) => {
            eprintln!("invalid internal TUN invocation: {error}");
            return Some(1);
        }
    };
    let role = match &mode {
        Some(InternalMode::Supervisor(_)) => ProcessRole::Supervisor,
        Some(InternalMode::Lease(_)) => ProcessRole::Lease,
        None => ProcessRole::Application,
    };
    if let Err(error) = validate_euid(role, unsafe { libc::geteuid() }) {
        eprintln!("{error}");
        return Some(1);
    }
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == override_js::ARG)
    {
        return Some(i32::from(override_js::worker().is_err()));
    }
    let mode = mode?;
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("failed to initialize internal TUN runtime: {error}");
            return Some(1);
        }
    };
    match mode {
        InternalMode::Supervisor(args) => match runtime.block_on(tun::supervisor::run(args)) {
            Ok(()) => Some(0),
            Err(error) => {
                eprintln!("internal TUN supervisor failed: {error}");
                Some(1)
            }
        },
        InternalMode::Lease(args) => match runtime.block_on(tun::lease::run(args)) {
            Ok(()) => Some(0),
            Err(error) => {
                let exit_code = error.exit_code();
                eprintln!("internal TUN lease failed: {error}");
                Some(exit_code)
            }
        },
    }
}

#[cfg(not(target_os = "macos"))]
pub fn run_internal_mode() -> Option<i32> {
    #[cfg(windows)]
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == sys::PROXY_WATCH_ARG)
    {
        return Some(i32::from(sys::watch_proxy_owner().is_err()));
    }
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == override_js::ARG)
    {
        return Some(i32::from(override_js::worker().is_err()));
    }
    None
}
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let context = tauri::generate_context!();
    #[cfg(windows)]
    let context = {
        let mut context = context;
        // WebView2 needs HTML5 file drops for the subscription import page.
        if let Some(main) = context
            .config_mut()
            .app
            .windows
            .iter_mut()
            .find(|w| w.label == "main")
        {
            main.drag_drop_enabled = false;
        }
        context
    };
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| {
            let _ = desktop::show_main_window(app.clone());
        }))
        .plugin(tauri_plugin_autostart::Builder::new().build())
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .manage(desktop::WindowShortcut::default())
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(substore::Service::default())
        .manage(sys::SystemProxyState::new())
        .manage(exit::ExitCoordinator::new())
        .invoke_handler(tauri::generate_handler![
            profiles::backup::transfer_backup,
            #[cfg(target_os = "macos")]
            update::check_update,
            #[cfg(target_os = "macos")]
            update::open_release,
            #[cfg(target_os = "macos")]
            update::install_update,
            #[cfg(windows)]
            windows::update::check_update,
            #[cfg(windows)]
            windows::update::open_release,
            #[cfg(windows)]
            windows::update::install_update,
            #[cfg(windows)]
            windows::update::cancel_update,
            network::fetch_ip_info,
            network::measure_latency,
            #[cfg(target_os = "macos")]
            substore::open_substore,
            substore::stop_substore,
            sys::set_widget_mouse_passthrough,
            sys::apply_system_proxy,
            sys::save_system_proxy_settings,
            sys::trigger_system_proxy,
            sys::get_system_proxy_state,
            sys::get_pac_port,
            app_info::get_app_info,
            desktop::login_item,
            desktop::set_window_shortcut,
            desktop::set_native_theme,
            desktop::show_main_window,
            desktop::close_main_window,
            desktop::show_floating_window,
            desktop::close_floating_window,
            desktop::set_always_on_top,
            desktop::is_always_on_top,
            desktop::quit_app,
            desktop::get_runtime_config,
            desktop::get_runtime_config_str,
            core::get_core_state,
            core::start_core,
            core::stop_core,
            core::restart_core,
            core::set_outbound_mode,
            controller::mihomo_version,
            controller::mihomo_groups,
            controller::mihomo_rules,
            controller::mihomo_change_proxy,
            controller::mihomo_unfixed_proxy,
            controller::mihomo_close_connection,
            controller::mihomo_close_all_connections,
            controller::mihomo_rules_disable,
            controller::mihomo_proxy_delay,
            controller::mihomo_group_delay,
            config::get_app_config,
            config::patch_app_config,
            config::get_controled_mihomo_config,
            config::patch_controled_mihomo_config,
            config::get_profile_config,
            profiles::set_profile_config,
            profiles::get_current_profile_item,
            profiles::get_profile_item,
            profiles::get_profile_str,
            profiles::set_profile_str,
            #[cfg(windows)]
            profiles::pick_profile_file,
            profiles::add_profile_item,
            profiles::refresh_profile_item,
            profiles::update_profile_item,
            profiles::remove_profile_item,
            profiles::change_current_profile,
            config::get_override_config,
            config::runtime::set_override_config,
            config::runtime::set_section_control,
            config::runtime::apply_runtime_settings,
            controller::list_providers,
            controller::update_resource,
            profiles::download_override,
            migration::get_legacy_migration_state,
            migration::discover_legacy_data,
            migration::run_legacy_migration,
            migration::skip_legacy_migration,
            #[cfg(target_os = "macos")]
            tun::commands::get_tun_state,
            #[cfg(target_os = "macos")]
            tun::commands::authorize_tun_session,
            #[cfg(target_os = "macos")]
            tun::commands::set_tun_enabled,
            #[cfg(target_os = "macos")]
            tun::commands::apply_tun_settings,
            #[cfg(target_os = "macos")]
            tun::commands::recover_tun_on_webview_ready,
            #[cfg(windows)]
            windows::tun::apply_windows_tun_settings,
            #[cfg(windows)]
            windows::tun::repair_windows_tun_settings,
            #[cfg(windows)]
            windows::tun::manage_windows_tun_service,
            #[cfg(windows)]
            windows::tun::get_tun_state,
            #[cfg(windows)]
            windows::tun::set_tun_enabled,
            #[cfg(windows)]
            windows::recover_windows_on_webview_ready
        ])
        .setup(move |app| {
            let app_data_dir = app.path().app_data_dir()?;
            #[cfg(windows)]
            windows::update::remove_previous_installer(app.handle());
            #[cfg(windows)]
            app.state::<sys::SystemProxyState>()
                .recover_windows_proxy(&app_data_dir)?;
            profiles::backup::recover(&app_data_dir).map_err(std::io::Error::other)?;
            let migration_state = migration::LegacyMigrationState::new(
                app_data_dir.clone(),
                std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from("/var/empty")),
            )?;
            let migration_gate = migration_state.config_gate();
            app.manage(migration_state);
            let config_state =
                config::ConfigState::new_with_migration_gate(app_data_dir.clone(), migration_gate);
            let profile_state = profiles::ProfileState::new(app_data_dir.clone());
            app.manage(config_state);
            app.manage(profile_state);
            let core_data_dir = app.path().app_data_dir()?;
            #[cfg(target_os = "macos")]
            {
                let resource_dir = app.path().resource_dir()?;
                let tun_launcher = std::sync::Arc::new(tun::client::ProductionTunLauncher::new(
                    resource_dir,
                    core_data_dir.join("data"),
                ));
                app.manage(tun_launcher.clone());
                app.manage(tun::commands::TunCommandState::new(
                    false,
                    tun_launcher.clone(),
                ));
                app.manage(tun::dns::DnsOwnershipState::production(
                    app_data_dir.clone(),
                    tun_launcher.clone(),
                ));
                app.manage(core::new_packaged_core_state(
                    app.handle(),
                    core_data_dir,
                    tun_launcher,
                )?);
            }
            #[cfg(windows)]
            app.manage(windows::packaged_core(app.handle(), core_data_dir)?);

            if cfg!(debug_assertions) {
                app.handle().plugin(
                    tauri_plugin_log::Builder::default()
                        .level(log::LevelFilter::Info)
                        .build(),
                )?;
            }
            #[cfg(target_os = "macos")]
            sys::setup_floating_window(app.handle());

            let proxy = app.state::<sys::SystemProxyState>();
            proxy.start_reconcile_loop(app.handle().clone());
            #[cfg(target_os = "macos")]
            power::start_power_notifications(app.handle().clone());
            tray::setup(app)?;
            #[cfg(windows)]
            windows::tun::watch(app.handle().clone());

            Ok(())
        })
        .build(context)
        .expect("error while building tauri application")
        .run(|app, event| match event {
            tauri::RunEvent::WindowEvent {
                label,
                event: tauri::WindowEvent::CloseRequested { api, .. },
                ..
            } if label == "main" => {
                api.prevent_close();
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.hide();
                }
            }
            #[cfg(target_os = "macos")]
            tauri::RunEvent::Reopen { .. } => {
                let _ = desktop::show_main_window(app.clone());
            }
            tauri::RunEvent::Resumed => {
                let app = app.clone();
                tauri::async_runtime::spawn(async move {
                    sys::reconcile_system_proxy(app, true).await;
                });
            }
            tauri::RunEvent::ExitRequested { api, code, .. } => {
                let coordinator = app.state::<exit::ExitCoordinator>();
                // app.exit() raises a second ExitRequested after cleanup.
                if coordinator.cleanup_finished() {
                    return;
                }
                api.prevent_exit();
                if let Some(cleanup) = coordinator.start(app) {
                    let app = app.clone();
                    let code = code.unwrap_or(0);
                    tauri::async_runtime::spawn(async move {
                        let coordinator = app.state::<exit::ExitCoordinator>();
                        coordinator.run(app.clone(), code, cleanup).await;
                    });
                }
            }
            _ => {}
        });
}
