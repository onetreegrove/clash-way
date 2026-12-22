use serde::Serialize;
use tauri::AppHandle;

#[derive(Debug, PartialEq, Serialize)]
pub struct AppInfo {
    pub version: String,
    pub platform: String,
}

impl AppInfo {
    pub fn new(version: impl Into<String>) -> Self {
        Self {
            version: version.into(),
            platform: if cfg!(windows) { "win32" } else { "darwin" }.to_string(),
        }
    }
}

#[tauri::command]
pub fn get_app_info(app: AppHandle) -> AppInfo {
    AppInfo::new(app.package_info().version.to_string())
}

#[cfg(test)]
mod tests {
    use super::AppInfo;

    #[test]
    fn app_info_uses_the_supplied_version_and_platform() {
        let info = AppInfo::new("1.9.6");
        assert_eq!(info.version, "1.9.6");
        #[cfg(windows)]
        assert_eq!(info.platform, "win32");
        #[cfg(target_os = "macos")]
        assert_eq!(info.platform, "darwin");
    }
}
