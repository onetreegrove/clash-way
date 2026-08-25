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
            platform: "darwin".to_string(),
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
    fn app_info_uses_the_supplied_version_and_macos_platform() {
        assert_eq!(
            AppInfo::new("1.9.6"),
            AppInfo {
                version: "1.9.6".to_string(),
                platform: "darwin".to_string(),
            }
        );
    }
}
