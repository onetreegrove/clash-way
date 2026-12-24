//! Only a verified Windows NSIS package may be handed to the shutdown coordinator.
//! Webviews can request a version, never a URL, destination or installer arguments.
use base64::{engine::general_purpose::STANDARD, Engine};
use minisign_verify::{PublicKey, Signature};
use semver::Version;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    fs::{self, File, OpenOptions},
    io::Read,
    os::windows::fs::OpenOptionsExt,
    path::PathBuf,
    sync::Mutex,
    time::Duration,
};
use tauri::{ipc::Channel, AppHandle, Manager};
use tauri_plugin_shell::ShellExt;
use tokio::sync::oneshot;

const RELEASES: &str = "https://github.com/onetreegrove/clash-way/releases";
const KEY: Option<&str> = option_env!("CLASH_WAY_UPDATER_PUBKEY");
const LIMIT: usize = 256 * 1024 * 1024;
static CANCEL: Mutex<Option<oneshot::Sender<()>>> = Mutex::new(None);

#[derive(Deserialize)]
struct Manifest {
    version: String,
    #[serde(default)]
    notes: String,
    platforms: Platforms,
}

#[derive(Deserialize)]
struct Platforms {
    #[serde(rename = "windows-x86_64")]
    windows: Asset,
}

#[derive(Deserialize)]
struct Asset {
    url: String,
    signature: String,
}

impl Manifest {
    fn filename(&self) -> String {
        format!("clash-way-{}-windows-x86_64-setup.exe", self.version)
    }

    fn parse(bytes: &[u8], current: &Version) -> Result<Option<Self>, String> {
        let item: Self =
            serde_json::from_slice(bytes).map_err(|_| "Invalid Windows update metadata")?;
        let version =
            Version::parse(&item.version).map_err(|_| "Invalid Windows update version")?;
        if !version.build.is_empty() || !version.pre.is_empty() || version <= *current {
            return Ok(None);
        }
        item.validate_asset(&version)?;
        Ok(Some(item))
    }

    fn validate_asset(&self, version: &Version) -> Result<(), String> {
        let url = format!("{RELEASES}/download/v{version}/{}", self.filename());
        if self.platforms.windows.url != url || self.platforms.windows.signature.trim().is_empty() {
            return Err("Unexpected Windows update asset or missing signature".into());
        }
        Ok(())
    }

    fn verify(&self, key: &str, bytes: &[u8]) -> Result<(), String> {
        fn decode(encoded: &str) -> Result<String, String> {
            STANDARD
                .decode(encoded.trim())
                .ok()
                .and_then(|raw| String::from_utf8(raw).ok())
                .ok_or_else(|| "Invalid update signature encoding".into())
        }
        let public = PublicKey::decode(&decode(key)?).map_err(|_| "Invalid release key")?;
        let sig = Signature::decode(&decode(&self.platforms.windows.signature)?)
            .map_err(|_| "Invalid update signature")?;
        public
            .verify(bytes, &sig, true)
            .map_err(|_| "Windows update signature verification failed")?;
        let expected = format!("file:{}", self.filename());
        if !sig.trusted_comment().split('\t').any(|s| s == expected) {
            return Err("Signed Windows update name mismatch".into());
        }
        Ok(())
    }
}

fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .https_only(true)
        .user_agent("Clash-Way")
        .connect_timeout(Duration::from_secs(12))
        .build()
        .map_err(|_| "HTTPS unavailable".into())
}

async fn candidate(
    client: &reqwest::Client,
    current: &Version,
) -> Result<Option<Manifest>, String> {
    if !cfg!(target_arch = "x86_64") {
        return Err("Windows updates require an x64 build".into());
    }
    let response = client
        .get(format!("{RELEASES}/latest/download/latest-windows.json"))
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|_| "Windows update check failed")?;
    // Older, macOS-only releases do not have a Windows feed.
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    Manifest::parse(
        &crate::network::bounded(response, 1024 * 1024).await?,
        current,
    )
}

#[tauri::command]
pub async fn check_update(app: AppHandle) -> Result<Option<Value>, String> {
    let update = candidate(&client()?, &app.package_info().version).await?;
    Ok(update.map(|item| {
        json!({
            "version": item.version, "changelog": item.notes,
            "manual": KEY.is_none_or(|key| key.trim().is_empty())
        })
    }))
}

#[tauri::command]
#[allow(deprecated)]
pub fn open_release(app: AppHandle) -> Result<(), String> {
    app.shell()
        .open(format!("{RELEASES}/latest"), None)
        .map_err(|e| e.to_string())
}

async fn receive(
    mut response: reqwest::Response,
    progress: impl Fn(u64, Option<u64>),
) -> Result<Vec<u8>, String> {
    let total = response.content_length();
    if total.is_some_and(|n| n > LIMIT as u64) {
        return Err("Windows installer is too large".into());
    }
    let mut bytes = Vec::new();
    let mut reported = 0;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "Windows update download interrupted")?
    {
        if chunk.len() > LIMIT - bytes.len() {
            return Err("Windows installer is too large".into());
        }
        bytes.extend_from_slice(&chunk);
        if bytes.len() - reported >= 256 * 1024 {
            reported = bytes.len();
            progress(reported as u64, total);
        }
    }
    if bytes.is_empty() || total.is_some_and(|n| n != bytes.len() as u64) {
        return Err("Incomplete Windows installer".into());
    }
    Ok(bytes)
}

async fn download(
    app: &AppHandle,
    version: &str,
    progress: &Channel<Value>,
) -> Result<(Manifest, Vec<u8>), String> {
    let client = client()?;
    let item = candidate(&client, &app.package_info().version)
        .await?
        .filter(|item| item.version == version)
        .ok_or("Windows update changed. Check again.")?;
    let response = client
        .get(&item.platforms.windows.url)
        .timeout(Duration::from_secs(300))
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|_| "Windows update download failed")?;
    let bytes = receive(response, |received, total| {
        let _ = progress.send(json!({"phase":"download","received":received,"total":total}));
    })
    .await?;
    Ok((item, bytes))
}

#[tauri::command]
pub fn cancel_update() {
    if let Some(tx) = CANCEL.lock().unwrap().take() {
        let _ = tx.send(());
    }
}

#[tauri::command]
pub async fn install_update(
    app: AppHandle,
    version: String,
    progress: Channel<Value>,
) -> Result<(), String> {
    static INSTALL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = INSTALL
        .try_lock()
        .map_err(|_| "A Windows update is already active")?;
    let key = KEY
        .filter(|key| !key.trim().is_empty())
        .ok_or("Missing Windows release key")?;
    let (tx, rx) = oneshot::channel();
    *CANCEL.lock().unwrap() = Some(tx);
    let result = tokio::select! {
        biased;
        _ = rx => return Err("cancelled".into()),
        result = download(&app, &version, &progress) => result,
    };
    if CANCEL.lock().unwrap().take().is_none() {
        return Err("cancelled".into());
    }
    let (item, bytes) = result?;
    let _ = progress.send(json!({"phase":"verify"}));
    let path = installer_path(&app)?;
    let installer = tokio::task::spawn_blocking(move || {
        item.verify(key, &bytes)?;
        Installer::stage(path, bytes)
    })
    .await
    .map_err(|_| "Windows update verification interrupted")??;
    let coordinator = app.state::<crate::exit::ExitCoordinator>();
    let cleanup = coordinator
        .start(&app)
        .ok_or("Application is already closing")?;
    app.manage(installer);
    let _ = progress.send(json!({"phase":"shutdown"}));
    coordinator.run(app.clone(), 0, cleanup).await;
    Ok(())
}

fn installer_path(app: &AppHandle) -> Result<PathBuf, String> {
    app.path()
        .app_cache_dir()
        .map(|dir| dir.join("Clash-Way-Update.exe"))
        .map_err(|e| e.to_string())
}

pub(crate) fn remove_previous_installer(app: &AppHandle) {
    if let Ok(path) = installer_path(app) {
        let _ = fs::remove_file(path);
    }
}

struct Installer {
    // Deny writes and deletion between comparing the on-disk file and CreateProcess.
    _lock: File,
    path: tempfile::TempPath,
}

impl Installer {
    fn stage(path: PathBuf, bytes: Vec<u8>) -> Result<Self, String> {
        use std::io::Write;
        let dir = path.parent().ok_or("Missing update cache")?;
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let mut output = File::create_new(&path).map_err(|e| e.to_string())?;
        let path = tempfile::TempPath::try_from_path(path).map_err(|e| e.to_string())?;
        let written = output.write_all(&bytes);
        drop(output);
        written.map_err(|e| e.to_string())?;
        let mut lock = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&path)
            .map_err(|e| e.to_string())?;
        let mut buffer = [0; 65536];
        for chunk in bytes.chunks(buffer.len()) {
            let slice = &mut buffer[..chunk.len()];
            lock.read_exact(slice).map_err(|e| e.to_string())?;
            if slice != chunk {
                return Err("Windows installer changed on disk".into());
            }
        }
        if lock.metadata().map_err(|e| e.to_string())?.len() != bytes.len() as u64 {
            return Err("Windows installer changed size".into());
        }
        Ok(Self { path, _lock: lock })
    }
}

// Tauri's Windows updater exits the process immediately. Launch NSIS only after
// the normal shutdown has restored WinINet and released the TUN service.
pub(crate) fn finish(app: &AppHandle, clean: bool) {
    let Some(installer) = app.try_state::<Installer>() else {
        return;
    };
    let error = if clean {
        match std::process::Command::new(&installer.path)
            .args(["/P", "/UPDATE", "/R"])
            .spawn()
        {
            Ok(_) => return,
            Err(error) => format!("Could not start the installer: {error}"),
        }
    } else {
        "Network cleanup failed or timed out. The update was cancelled.".to_owned()
    };
    log::error!("{error}");
    rfd::MessageDialog::new()
        .set_title("Clash Way")
        .set_level(rfd::MessageLevel::Error)
        .set_description(error)
        .show();
}

#[cfg(test)]
mod tests {
    use super::*;

    // Only an explicit, version-pinned test may accept a prerelease. Exercise
    // the production parser too, to ensure stable clients ignore these assets.
    fn release_fixture(metadata: &[u8]) -> Manifest {
        let version = Version::parse(env!("CARGO_PKG_VERSION")).unwrap();
        let current = Version::new(0, 0, 0);
        let stable = Manifest::parse(metadata, &current).unwrap();
        let item = if version.pre.is_empty() {
            stable.unwrap()
        } else {
            assert!(version.pre.as_str().starts_with("rc."));
            assert!(stable.is_none());
            let rc: Manifest = serde_json::from_slice(metadata).unwrap();
            rc.validate_asset(&version).unwrap();
            rc
        };
        assert_eq!(item.version, version.to_string());
        item
    }

    #[tokio::test]
    #[ignore = "requires a published Windows RC and a fresh output directory"]
    async fn published_windows_candidate() {
        use std::io::Write;
        let version = Version::parse(env!("CARGO_PKG_VERSION")).unwrap();
        assert!(version.pre.as_str().starts_with("rc."));
        let key = KEY.filter(|k| !k.trim().is_empty()).unwrap();
        let client = client().unwrap();
        let metadata = client
            .get(format!(
                "{RELEASES}/download/v{version}/latest-windows.json"
            ))
            .timeout(Duration::from_secs(45))
            .send()
            .await
            .unwrap();
        let item = release_fixture(
            &crate::network::bounded(metadata, 1024 * 1024)
                .await
                .unwrap(),
        );
        let response = client
            .get(&item.platforms.windows.url)
            .timeout(Duration::from_secs(300))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let bytes = receive(response, |_, _| {}).await.unwrap();
        item.verify(key, &bytes).unwrap();
        assert!(item.verify(key, &bytes[..bytes.len() - 1]).is_err());
        let dir = PathBuf::from(std::env::var_os("CW_UPDATE_FIXTURE").unwrap());
        File::create_new(dir.join(item.filename()))
            .unwrap()
            .write_all(&bytes)
            .unwrap();
        println!("Verified {version} from GitHub Releases ({} bytes), rejected truncated installer and excluded RC from stable updates", bytes.len());
    }

    #[tokio::test]
    #[ignore = "requires the signed NSIS fixture from the Windows build"]
    async fn signed_windows_update() {
        let dir = PathBuf::from(std::env::var_os("CW_UPDATE_FIXTURE").unwrap());
        let metadata = fs::read(dir.join("latest-windows.json")).unwrap();
        let key = fs::read_to_string(dir.join("update.pub")).unwrap();
        let item = release_fixture(&metadata);
        let version = Version::parse(&item.version).unwrap();
        assert!(Manifest::parse(&metadata, &version).unwrap().is_none());
        let mut invalid: Value = serde_json::from_slice(&metadata).unwrap();
        invalid["platforms"]["windows-x86_64"]["url"] = json!("https://example.invalid/setup.exe");
        let invalid: Manifest = serde_json::from_value(invalid).unwrap();
        assert!(invalid.validate_asset(&version).is_err());

        // Only this test uses loopback. No app, proxy, TUN or installer is started.
        let bytes = fs::read(dir.join(item.filename())).unwrap();
        let expected = bytes.len();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router =
            axum::Router::new().route("/", axum::routing::get(move || async move { bytes }));
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let response = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .get(format!("http://{addr}/"))
            .send()
            .await
            .unwrap();
        let mut bytes = receive(response, |received, total| {
            assert_eq!(total, Some(expected as u64));
            assert!(received <= expected as u64);
        })
        .await
        .unwrap();
        server.abort();
        item.verify(&key, &bytes).unwrap();
        let mut relabelled = item;
        relabelled.version = "99.99.99".into();
        assert!(relabelled
            .verify(&key, &bytes)
            .unwrap_err()
            .contains("name mismatch"));
        bytes[0] ^= 1;
        assert!(relabelled
            .verify(&key, &bytes)
            .unwrap_err()
            .contains("signature verification failed"));
        bytes[0] ^= 1;
        let temp = tempfile::tempdir_in(dir).unwrap();
        let path = temp.path().join("Clash-Way-Update.exe");
        let staged = Installer::stage(path.clone(), bytes).unwrap();
        assert!(OpenOptions::new().write(true).open(&path).is_err());
        drop(staged);
        assert!(!path.exists());
        let (tx, rx) = oneshot::channel();
        *CANCEL.lock().unwrap() = Some(tx);
        cancel_update();
        rx.await.unwrap();
        println!("Windows x64: downloaded {expected} bytes, verified signature, rejected tampering, renamed version, foreign URL and same version, checked file lock, cleanup and cancellation");
    }
}
