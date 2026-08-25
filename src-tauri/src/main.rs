// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn dispatch_internal_before_app(
    internal: impl FnOnce() -> Option<i32>,
    run_app: impl FnOnce(),
) -> Option<i32> {
    match internal() {
        Some(code) => Some(code),
        None => {
            run_app();
            None
        }
    }
}

fn main() {
    if let Some(code) = dispatch_internal_before_app(app_lib::run_internal_mode, app_lib::run) {
        std::process::exit(code);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn internal_mode_never_initializes_tauri() {
        let ran = AtomicBool::new(false);
        let code = dispatch_internal_before_app(|| Some(7), || ran.store(true, Ordering::SeqCst));
        assert_eq!(code, Some(7));
        assert!(!ran.load(Ordering::SeqCst));
    }
}
