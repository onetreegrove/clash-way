use std::process::Command;
use tauri::{AppHandle, Manager};
use tauri_plugin_shell::process::CommandEvent;
use tauri_plugin_shell::ShellExt;

#[cfg(target_arch = "aarch64")]
const TARGET_TRIPLE: &str = "aarch64-apple-darwin";
#[cfg(target_arch = "x86_64")]
const TARGET_TRIPLE: &str = "x86_64-apple-darwin";

pub fn start_mihomo_core(app: &AppHandle) -> Result<(), String> {
    let shell = app.shell();
    let sidecar = shell.sidecar("mihomo").map_err(|e| e.to_string())?;
    let (mut rx, _tx) = sidecar.spawn().map_err(|e| e.to_string())?;

    // Spawn background reader task to log stdout/stderr of the sidecar
    tauri::async_runtime::spawn(async move {
        while let Some(event) = rx.recv().await {
            match event {
                CommandEvent::Stdout(line) => {
                    log::info!("Mihomo core stdout: {}", String::from_utf8_lossy(&line).trim());
                }
                CommandEvent::Stderr(line) => {
                    log::warn!("Mihomo core stderr: {}", String::from_utf8_lossy(&line).trim());
                }
                CommandEvent::Terminated(payload) => {
                    log::info!("Mihomo core terminated with status: {:?}", payload.code);
                }
                _ => {}
            }
        }
    });

    Ok(())
}

#[tauri::command]
pub fn start_core_command(app: tauri::AppHandle) -> Result<(), String> {
    start_mihomo_core(&app)
}

pub fn get_sidecar_path(app: &AppHandle) -> Result<std::path::PathBuf, String> {
    let current_exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let exe_dir = current_exe.parent().ok_or_else(|| "Failed to get executable directory".to_string())?;
    
    // In production, the sidecar has the target triple inside Contents/MacOS/
    let sidecar_prod = exe_dir.join(format!("mihomo-{}", TARGET_TRIPLE));
    // In development target/debug/ or target/release/
    let sidecar_dev = exe_dir.join("mihomo");
    
    if sidecar_prod.exists() {
        Ok(sidecar_prod)
    } else if sidecar_dev.exists() {
        Ok(sidecar_dev)
    } else {
        // Fallback to resources directory
        let resource_dir = app.path().resource_dir().map_err(|e| e.to_string())?;
        Ok(resource_dir.join(format!("bin/mihomo-{}", TARGET_TRIPLE)))
    }
}

#[cfg(target_os = "macos")]
fn is_valid_setuid_helper(path: &std::path::Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::fs::PermissionsExt;
    if let Ok(meta) = path.metadata() {
        meta.uid() == 0 && (meta.permissions().mode() & 0o4000) != 0
    } else {
        false
    }
}

#[cfg(not(target_os = "macos"))]
fn is_valid_setuid_helper(_path: &std::path::Path) -> bool {
    false
}

pub fn install_setuid_helper(sidecar_path: &std::path::Path) -> Result<(), String> {
    let script = format!(
        "do shell script \"mkdir -p /usr/local/bin && cp \\\"{}\\\" /usr/local/bin/clash-way-mihomo-helper && chown root /usr/local/bin/clash-way-mihomo-helper && chmod u+s /usr/local/bin/clash-way-mihomo-helper\" with administrator privileges",
        sidecar_path.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"")
    );
    let status = Command::new("osascript")
        .args(&["-e", &script])
        .status()
        .map_err(|e| e.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err("Helper installation denied by user".to_string())
    }
}

#[tauri::command]
pub async fn elevate_core_command(app: tauri::AppHandle) -> Result<(), String> {
    let sidecar_path = get_sidecar_path(&app)?;
    let helper_path = std::path::Path::new("/usr/local/bin/clash-way-mihomo-helper");
    
    // Check if helper is installed and valid
    let helper_valid = is_valid_setuid_helper(helper_path);
    if !helper_valid {
        install_setuid_helper(&sidecar_path)?;
    }
    
    let config_dir = app.path().app_config_dir().map_err(|e| e.to_string())?;
    if !config_dir.exists() {
        std::fs::create_dir_all(&config_dir).map_err(|e| e.to_string())?;
    }
    
    // Spawn the helper process in the background as a child of our application
    let mut child = tokio::process::Command::new(helper_path)
        .arg("-d")
        .arg(&config_dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("Failed to spawn elevated core: {}", e))?;
        
    // Spawn task to read logs
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    
    tauri::async_runtime::spawn(async move {
        use tokio::io::AsyncBufReadExt;
        let mut reader = tokio::io::BufReader::new(stdout).lines();
        while let Ok(Some(line)) = reader.next_line().await {
            log::info!("Mihomo elevated core: {}", line);
        }
    });
    
    tauri::async_runtime::spawn(async move {
        use tokio::io::AsyncBufReadExt;
        let mut reader = tokio::io::BufReader::new(stderr).lines();
        while let Ok(Some(line)) = reader.next_line().await {
            log::warn!("Mihomo elevated core stderr: {}", line);
        }
    });

    Ok(())
}
