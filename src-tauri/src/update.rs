use serde_json::{json, Value};
use std::time::Duration;
use tauri::AppHandle;
use tauri_plugin_updater::{Update, UpdaterExt};

const RELEASES: &str = "https://github.com/onetreegrove/clash-way/releases";
const KEY: Option<&str> = option_env!("CLASH_WAY_UPDATER_PUBKEY");

fn asset(version: &str) -> String {
    format!(
        "{RELEASES}/download/v{version}/clash-way-{version}-{}.app.tar.gz",
        std::env::consts::ARCH
    )
}

async fn candidate(app: &AppHandle) -> Result<Option<Update>, String> {
    let key = KEY
        .filter(|k| !k.trim().is_empty())
        .ok_or("No release key")?;
    let endpoint = format!("{RELEASES}/latest/download/latest.json")
        .parse()
        .map_err(|_| "Invalid update endpoint")?;
    let update = app
        .updater_builder()
        .pubkey(key)
        .timeout(Duration::from_secs(180))
        .endpoints(vec![endpoint])
        .map_err(|e| e.to_string())?
        .build()
        .map_err(|e| e.to_string())?
        .check()
        .await
        .map_err(|_| "Signed update check failed")?;
    if let Some(item) = &update {
        if item.signature.trim().is_empty() || item.download_url.as_str() != asset(&item.version) {
            return Err("Unexpected release asset or missing signature".into());
        }
    }
    Ok(update)
}

#[tauri::command]
pub async fn check_update(app: AppHandle, manual: bool) -> Result<Option<Value>, String> {
    if KEY.is_none_or(|key| key.trim().is_empty()) {
        if !manual {
            return Ok(None);
        }
        let response = reqwest::Client::builder()
            .https_only(true)
            .timeout(Duration::from_secs(12))
            .user_agent("Clash-Way")
            .build()
            .map_err(|_| "HTTPS unavailable")?
            .get("https://api.github.com/repos/onetreegrove/clash-way/releases/latest")
            .send()
            .await
            .map_err(|_| "GitHub unavailable")?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let data: Value =
            serde_json::from_slice(&crate::network::bounded(response, 1024 * 1024).await?)
                .map_err(|_| "Bad release data")?;
        let version = semver::Version::parse(
            data["tag_name"]
                .as_str()
                .unwrap_or_default()
                .trim_start_matches('v'),
        )
        .map_err(|_| "Invalid version")?;
        if version <= app.package_info().version {
            return Ok(None);
        }
        return Ok(Some(
            json!({"version":version.to_string(),"changelog":data["body"].as_str().unwrap_or_default(),"manual":true}),
        ));
    }
    Ok(candidate(&app).await?.map(|item|json!({"version":item.version,"changelog":item.body.unwrap_or_default(),"manual":false})))
}

#[tauri::command]
pub async fn open_release() -> Result<(), String> {
    tokio::process::Command::new("/usr/bin/open")
        .arg(format!("{RELEASES}/latest"))
        .status()
        .await
        .map_err(|e| e.to_string())?
        .success()
        .then_some(())
        .ok_or("Unable to open GitHub".into())
}

#[tauri::command]
pub async fn install_update(app: AppHandle, version: String) -> Result<(), String> {
    static INSTALL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = INSTALL
        .try_lock()
        .map_err(|_| "An installation is already in progress")?;
    let item = candidate(&app)
        .await?
        .filter(|u| u.version == version)
        .ok_or("Update changed. Check again.")?;
    // The updater validates the archive's signature before installation.
    let archive = item
        .download(|_, _| {}, || {})
        .await
        .map_err(|e| format!("Update failed: {e}"))?;
    // Tauri CLI 2.11 signs the filename in the global signature. Bind the
    // signed name to both the requested version and the native architecture.
    use base64::Engine;
    let raw = base64::engine::general_purpose::STANDARD
        .decode(item.signature.trim())
        .map_err(|_| "Invalid signature")?;
    let signature = minisign_verify::Signature::decode(
        std::str::from_utf8(&raw).map_err(|_| "Invalid signature")?,
    )
    .map_err(|_| "Invalid signature")?;
    let filename = format!(
        "file:clash-way-{version}-{}.app.tar.gz",
        std::env::consts::ARCH
    );
    if !signature
        .trusted_comment()
        .split('\t')
        .any(|field| field == filename)
    {
        return Err("Signed package name mismatch".into());
    }
    item.install(archive).map_err(|e| e.to_string())?;
    crate::desktop::quit_app(app);
    Ok(())
}

#[test]
fn release_assets_are_version_and_architecture_specific() {
    let expected = asset("2.0.0");
    assert!(expected.ends_with(&format!(
        "/v2.0.0/clash-way-2.0.0-{}.app.tar.gz",
        std::env::consts::ARCH
    )));
    assert_ne!(asset("1.9.6"), expected);
}
