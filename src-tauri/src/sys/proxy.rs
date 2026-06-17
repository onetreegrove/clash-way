use sysproxy::Sysproxy;

pub fn set_system_proxy(enable: bool, host: &str, port: u16) -> Result<(), sysproxy::Error> {
    let proxy = Sysproxy {
        enable,
        host: host.to_string(),
        port,
        bypass: "localhost,127.0.0.1".to_string(),
    };
    proxy.set_system_proxy()
}

#[tauri::command]
pub async fn set_system_proxy_command(enable: bool, host: String, port: u16) -> Result<(), String> {
    tokio::task::spawn_blocking(move || set_system_proxy(enable, &host, port))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[cfg(target_os = "macos")]
pub async fn set_macos_auto_proxy(enable: bool, pac_url: &str) -> Result<(), String> {
    use tokio::process::Command;
    let output = Command::new("networksetup")
        .arg("-listallnetworkservices")
        .output()
        .await
        .map_err(|e| e.to_string())?;

    if !output.status.success() {
        return Err(format!(
            "Failed to retrieve network services: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }

    let services_str = String::from_utf8_lossy(&output.stdout);
    let mut lines = services_str.lines();
    lines.next(); // Skip explanation header statement
    for line in lines {
        let service = line.trim();
        if service.is_empty() || service.starts_with("*") {
            continue;
        }

        if enable {
            let s1 = Command::new("networksetup")
                .args(&["-setautoproxyurl", service, pac_url])
                .status()
                .await;
            let s2 = Command::new("networksetup")
                .args(&["-setautoproxystate", service, "on"])
                .status()
                .await;
            match s1 {
                Ok(status) if !status.success() => {
                    log::warn!("Failed to set auto proxy URL for service: {}", service);
                }
                Err(e) => {
                    log::error!(
                        "Error executing networksetup for service {}: {}",
                        service,
                        e
                    );
                }
                _ => {}
            }
            match s2 {
                Ok(status) if !status.success() => {
                    log::warn!("Failed to enable auto proxy for service: {}", service);
                }
                Err(e) => {
                    log::error!(
                        "Error executing networksetup for service {}: {}",
                        service,
                        e
                    );
                }
                _ => {}
            }
        } else {
            let s = Command::new("networksetup")
                .args(&["-setautoproxystate", service, "off"])
                .status()
                .await;
            match s {
                Ok(status) if !status.success() => {
                    log::warn!("Failed to disable auto proxy for service: {}", service);
                }
                Err(e) => {
                    log::error!(
                        "Error executing networksetup for service {}: {}",
                        service,
                        e
                    );
                }
                _ => {}
            }
        }
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
pub async fn set_macos_auto_proxy(_enable: bool, _pac_url: &str) -> Result<(), String> {
    Ok(())
}

#[tauri::command]
pub async fn set_auto_proxy_command(enable: bool, pac_url: String) -> Result<(), String> {
    set_macos_auto_proxy(enable, &pac_url).await
}

#[cfg(test)]
mod tests {
    #[test]
    fn test_get_system_proxy() {
        let current = sysproxy::Sysproxy::get_system_proxy();
        // Just verify it doesn't panic and is callable.
        if let Ok(p) = current {
            println!("Current system proxy: {:?}", p);
        }
    }
}
